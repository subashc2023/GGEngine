//! Reads and patches the SPIR-V slangc writes.
//!
//! It checks a shader against [`Shaders::add`](super::Shaders::add)'s contract, because Vulkan
//! doesn't check it. It bounds a game's indices into the bindless set, because Vulkan leaves a read
//! past the set undefined. It decorates the shader's sampled images `NonUniform`, because Vulkan
//! requires it. All read instructions as the SPIR-V specification lays them out: a word of length
//! and opcode, then operands.

use std::collections::HashMap;
#[cfg(test)]
use std::collections::HashSet;

mod check;
mod fields;
mod patch;

pub(super) use check::breaches;
#[cfg(test)]
pub(super) use check::engine_breaches;
pub(super) use fields::misread;
pub(super) use patch::{bound_indices, decorate_non_uniform, return_no_motion, return_unlit};

/// SPIR-V's magic number, opening a module.
const MAGIC: u32 = 0x0723_0203;

/// The most a module's bound (one past its every ID) may be.
///
/// It's SPIR-V's universal limit, and spirv-val holds modules to it. It keeps the IDs the patches
/// add within a word.
const MOST_BOUND: u32 = 4_194_303;

// The opcodes read.
const OP_UNDEF: u32 = 1;
const OP_NAME: u32 = 5;
const OP_MEMBER_NAME: u32 = 6;
const OP_ENTRY_POINT: u32 = 15;
const OP_CAPABILITY: u32 = 17;
const OP_TYPE_BOOL: u32 = 20;
const OP_TYPE_INT: u32 = 21;
const OP_TYPE_FLOAT: u32 = 22;
const OP_TYPE_VECTOR: u32 = 23;
const OP_TYPE_MATRIX: u32 = 24;
const OP_TYPE_IMAGE: u32 = 25;
const OP_TYPE_SAMPLER: u32 = 26;
const OP_TYPE_SAMPLED_IMAGE: u32 = 27;
const OP_TYPE_ARRAY: u32 = 28;
const OP_TYPE_RUNTIME_ARRAY: u32 = 29;
const OP_TYPE_STRUCT: u32 = 30;
const OP_TYPE_POINTER: u32 = 32;
const OP_CONSTANT: u32 = 43;
const OP_CONSTANT_COMPOSITE: u32 = 44;
const OP_CONSTANT_NULL: u32 = 46;
const OP_SPEC_CONSTANT: u32 = 50;
const OP_SPEC_CONSTANT_OP: u32 = 52;
const OP_FUNCTION: u32 = 54;
#[cfg(test)]
const OP_FUNCTION_PARAMETER: u32 = 55;
const OP_FUNCTION_END: u32 = 56;
const OP_VARIABLE: u32 = 59;
const OP_LOAD: u32 = 61;
const OP_STORE: u32 = 62;
const OP_COPY_MEMORY: u32 = 63;
const OP_COPY_MEMORY_SIZED: u32 = 64;
const OP_ACCESS_CHAIN: u32 = 65;
const OP_IN_BOUNDS_ACCESS_CHAIN: u32 = 66;
const OP_PTR_ACCESS_CHAIN: u32 = 67;
const OP_ARRAY_LENGTH: u32 = 68;
const OP_IN_BOUNDS_PTR_ACCESS_CHAIN: u32 = 70;
const OP_DECORATE: u32 = 71;
const OP_MEMBER_DECORATE: u32 = 72;
const OP_COMPOSITE_CONSTRUCT: u32 = 80;
const OP_COMPOSITE_EXTRACT: u32 = 81;
const OP_SAMPLED_IMAGE: u32 = 86;
const OP_BITCAST: u32 = 124;
const OP_SELECT: u32 = 169;
const OP_U_LESS_THAN: u32 = 176;
const OP_KILL: u32 = 252;
const OP_RETURN: u32 = 253;
const OP_ATOMIC_STORE: u32 = 228;
const OP_ATOMIC_FLAG_CLEAR: u32 = 319;
const OP_TERMINATE_INVOCATION: u32 = 4416;
const OP_DEMOTE_TO_HELPER_INVOCATION: u32 = 5380;
#[cfg(test)]
const OP_TYPE_RAY_QUERY: u32 = 4472;

/// The instructions that make a value of a type, including a pointer.
///
/// The check follows them to see what a store writes through. They're `OpUndef`,
/// `OpFunctionParameter`, `OpFunctionCall`, `OpLoad`, the access chains, `OpCompositeExtract`,
/// `OpCopyObject`, `OpConvertUToPtr`, `OpBitcast`, `OpSelect` and `OpPhi`.
const MAKES_VALUES: [u32; 14] = [1, 55, 57, 61, 65, 66, 67, 70, 81, 83, 120, 124, 169, 245];

/// Whether `opcode` is an atomic operation other than `OpAtomicStore` and `OpAtomicFlagClear`.
/// Such an operation's pointer follows its result's type and ID.
fn is_atomic(opcode: u32) -> bool {
    matches!(opcode, 227 | 229..=242 | 318 | 5614 | 5615 | 6035)
}

// Decorations.
const BLOCK: u32 = 2;
const BUFFER_BLOCK: u32 = 3;
const ARRAY_STRIDE: u32 = 6;
const MATRIX_STRIDE: u32 = 7;
const BUILT_IN: u32 = 11;
const NON_WRITABLE: u32 = 24;
const LOCATION: u32 = 30;
const BINDING: u32 = 33;
const DESCRIPTOR_SET: u32 = 34;
const OFFSET: u32 = 35;
const NON_UNIFORM: u32 = 5300;

// Storage classes.
const UNIFORM_CONSTANT: u32 = 0;
const INPUT: u32 = 1;
const UNIFORM: u32 = 2;
const OUTPUT: u32 = 3;
const PUSH_CONSTANT: u32 = 9;
const STORAGE_BUFFER: u32 = 12;
const PHYSICAL_STORAGE_BUFFER: u32 = 5349;

// Execution models.
const VERTEX: u32 = 0;
const FRAGMENT: u32 = 4;

// Built-ins.
const SAMPLE_MASK: u32 = 20;
const FRAG_DEPTH: u32 = 22;
const VERTEX_INDEX: u32 = 42;
const INSTANCE_INDEX: u32 = 43;
const BASE_VERTEX: u32 = 4424;
const BASE_INSTANCE: u32 = 4425;
const DRAW_INDEX: u32 = 4426;

const DIM_2D: u32 = 1;
const DIM_3D: u32 = 2;
const DIM_CUBE: u32 = 3;

/// A type, as far as the check reads types.
enum Type {
    Bool,
    Int {
        width: u32,
        signed: bool,
    },
    Float {
        width: u32,
    },
    Vector {
        component: u32,
        count: u32,
    },
    Matrix {
        column: u32,
        count: u32,
    },
    Image(Image),
    Sampler,
    SampledImage,
    Array {
        element: u32,
        /// The constant's ID.
        length: u32,
    },
    RuntimeArray {
        element: u32,
    },
    Struct {
        members: Vec<u32>,
    },
    Pointer {
        storage: u32,
        pointee: u32,
    },
}

struct Image {
    /// The sampled type's ID.
    sampled: u32,
    dim: u32,
    arrayed: bool,
    multisampled: bool,
    /// 1 if sampled, 2 if read and written.
    usage: u32,
}

impl Image {
    /// A sampled 2D image or cube, like the bindless set's textures.
    fn is_texture(&self) -> bool {
        matches!(self.dim, DIM_2D | DIM_3D | DIM_CUBE)
            && (self.arrayed, self.multisampled, self.usage) == (false, false, 1)
    }
}

struct EntryPoint {
    model: u32,
    name: String,
    /// The global variables it uses, including inputs and outputs.
    interface: Vec<u32>,
}

/// A variable. `ty` is its pointer type.
struct Variable {
    id: u32,
    ty: u32,
    storage: u32,
}

/// What a module says, as far as the check reads it.
#[derive(Default)]
struct Module {
    capabilities: Vec<u32>,
    entry_points: Vec<EntryPoint>,
    names: HashMap<u32, String>,
    member_names: HashMap<(u32, u32), String>,
    /// Each ID's decorations, with their first operand, if any.
    decorations: HashMap<(u32, u32), u32>,
    /// By struct and member.
    member_decorations: HashMap<(u32, u32, u32), u32>,
    types: HashMap<u32, Type>,
    /// The first word of each constant's value.
    constants: HashMap<u32, u32>,
    variables: Vec<Variable>,
    /// The type of each value that can be a pointer.
    value_types: HashMap<u32, u32>,
    /// What stores, copies and atomic operations reach through.
    written: Vec<u32>,
}

impl Module {
    /// `None` if it isn't readable SPIR-V.
    fn read(spirv: &[u8]) -> Option<Self> {
        let words = words(spirv)?;
        let mut module = Self::default();
        for instruction in instructions(&words) {
            let (_, opcode, operands) = instruction?;
            module.take(opcode, operands)?;
        }
        Some(module)
    }

    /// Notes what an instruction says. `None` if it can't be read.
    fn take(&mut self, opcode: u32, operands: &[u32]) -> Option<()> {
        match (opcode, operands) {
            (OP_CAPABILITY, &[capability]) => self.capabilities.push(capability),
            (OP_ENTRY_POINT, &[model, _, ref rest @ ..]) => {
                let (name, length) = string(rest)?;
                let interface = rest[length..].to_vec();
                self.entry_points.push(EntryPoint {
                    model,
                    name,
                    interface,
                });
            }
            (OP_NAME, &[id, ref name @ ..]) => {
                self.names.insert(id, string(name)?.0);
            }
            (OP_MEMBER_NAME, &[id, member, ref name @ ..]) => {
                self.member_names.insert((id, member), string(name)?.0);
            }
            (OP_DECORATE, &[id, decoration, ref value @ ..]) => {
                let value = value.first().copied().unwrap_or_default();
                self.decorations.insert((id, decoration), value);
            }
            (OP_MEMBER_DECORATE, &[id, member, decoration, ref value @ ..]) => {
                let value = value.first().copied().unwrap_or_default();
                self.member_decorations
                    .insert((id, member, decoration), value);
            }
            (OP_TYPE_BOOL, &[id]) => self.add_type(id, Type::Bool),
            (OP_TYPE_INT, &[id, width, signedness]) => {
                let signed = signedness != 0;
                self.add_type(id, Type::Int { width, signed });
            }
            (OP_TYPE_FLOAT, &[id, width, ..]) => self.add_type(id, Type::Float { width }),
            (OP_TYPE_VECTOR, &[id, component, count]) => {
                self.add_type(id, Type::Vector { component, count });
            }
            (OP_TYPE_MATRIX, &[id, column, count]) => {
                self.add_type(id, Type::Matrix { column, count });
            }
            (OP_TYPE_IMAGE, &[id, sampled, dim, _, arrayed, multisampled, usage, ..]) => {
                let image = Image {
                    sampled,
                    dim,
                    arrayed: arrayed != 0,
                    multisampled: multisampled != 0,
                    usage,
                };
                self.add_type(id, Type::Image(image));
            }
            (OP_TYPE_SAMPLER, &[id]) => self.add_type(id, Type::Sampler),
            (OP_TYPE_SAMPLED_IMAGE, &[id, _]) => self.add_type(id, Type::SampledImage),
            (OP_TYPE_ARRAY, &[id, element, length]) => {
                self.add_type(id, Type::Array { element, length });
            }
            (OP_TYPE_RUNTIME_ARRAY, &[id, element]) => {
                self.add_type(id, Type::RuntimeArray { element });
            }
            (OP_TYPE_STRUCT, &[id, ref members @ ..]) => {
                let members = members.to_vec();
                self.add_type(id, Type::Struct { members });
            }
            (OP_TYPE_POINTER, &[id, storage, pointee]) => {
                self.add_type(id, Type::Pointer { storage, pointee });
            }
            (OP_CONSTANT, &[_, id, value, ..]) => {
                self.constants.insert(id, value);
            }
            (OP_VARIABLE, &[ty, id, storage, ..]) => {
                self.value_types.insert(id, ty);
                self.variables.push(Variable { id, ty, storage });
            }
            (
                OP_STORE | OP_COPY_MEMORY | OP_COPY_MEMORY_SIZED | OP_ATOMIC_STORE
                | OP_ATOMIC_FLAG_CLEAR,
                &[pointer, ..],
            ) => self.written.push(pointer),
            (opcode, &[_, _, pointer, ..]) if is_atomic(opcode) => self.written.push(pointer),
            (opcode, &[ty, id, ..]) if MAKES_VALUES.contains(&opcode) => {
                self.value_types.insert(id, ty);
            }
            _ => {}
        }
        Some(())
    }

    fn add_type(&mut self, id: u32, ty: Type) {
        self.types.insert(id, ty);
    }

    fn decoration(&self, id: u32, decoration: u32) -> Option<u32> {
        self.decorations.get(&(id, decoration)).copied()
    }

    fn member_decoration(&self, id: u32, member: u32, decoration: u32) -> Option<u32> {
        (self.member_decorations)
            .get(&(id, member, decoration))
            .copied()
    }

    /// `id`'s name in the shader's source. A struct's name is as slangc named it, without the
    /// layout slangc adds.
    fn name(&self, id: u32) -> String {
        let Some(name) = self.names.get(&id) else {
            return format!("%{id}");
        };
        let name = name.strip_suffix("_logical").unwrap_or(name);
        let name = (name.strip_suffix("_natural"))
            .or_else(|| name.strip_suffix("_std430"))
            .unwrap_or(name);
        name.to_owned()
    }

    /// An entry point input's or output's name in the source.
    ///
    /// The name is a parameter's, or a field's of the struct the entry point returns. slangc names
    /// its variables like `entryPointParam_fragment_main.color`. `None` for what an entry point
    /// returns whole.
    fn interface_name(&self, id: u32) -> Option<String> {
        let name = self.names.get(&id)?;
        match name.rsplit_once('.') {
            Some((_, field)) => Some(field.to_owned()),
            None if name.starts_with("entryPointParam_") => None,
            None => Some(name.clone()),
        }
    }

    fn member_name(&self, id: u32, member: u32) -> String {
        (self.member_names.get(&(id, member)))
            .cloned()
            .unwrap_or_else(|| format!("member {member}"))
    }

    fn is_float(&self, ty: u32) -> bool {
        matches!(self.types.get(&ty), Some(Type::Float { width: 32 }))
    }

    /// Whether `ty` is a vector of two 32-bit integers, and if so whether signed: `Some(false)` for
    /// a uint2, `Some(true)` for an int2.
    fn signed_int2(&self, ty: u32) -> Option<bool> {
        let Some(&Type::Vector {
            component,
            count: 2,
        }) = self.types.get(&ty)
        else {
            return None;
        };
        match self.types.get(&component) {
            Some(&Type::Int { width: 32, signed }) => Some(signed),
            _ => None,
        }
    }

    /// What `pointer` points at, if it's of storage class `storage`.
    fn pointee(&self, pointer: u32, storage: u32) -> Option<u32> {
        match self.types.get(&pointer) {
            Some(&Type::Pointer {
                storage: found,
                pointee,
            }) if found == storage => Some(pointee),
            _ => None,
        }
    }
}

/// `spirv` as words, if it's whole words opening like a SPIR-V module does, with its bound within
/// [`MOST_BOUND`].
fn words(spirv: &[u8]) -> Option<Vec<u32>> {
    let (words, []) = spirv.as_chunks::<4>() else {
        return None;
    };
    let words: Vec<u32> = words.iter().map(|&word| u32::from_le_bytes(word)).collect();
    (words.len() >= 5 && words[0] == MAGIC && words[3] <= MOST_BOUND).then_some(words)
}

/// The instructions of a module's `words` after its header: each one's position, opcode and
/// operands.
///
/// Where an instruction can't be read, it gives `None` and then no more. Examples are an
/// instruction of no words and one running past the end.
fn instructions(words: &[u32]) -> impl Iterator<Item = Option<(usize, u32, &[u32])>> {
    let mut next = Some(5);
    std::iter::from_fn(move || {
        let at = next.filter(|&at| at < words.len())?;
        let length = (words[at] >> 16) as usize;
        // None for an instruction of no words too: its operands would end before they start.
        let operands = words.get(at + 1..at + length);
        next = operands.map(|_| at + length);
        Some(operands.map(|operands| (at, words[at] & 0xffff, operands)))
    })
}

/// The string `words` open with, and how many words it takes: UTF-8, ending in a zero byte, padded
/// to a whole word.
fn string(words: &[u32]) -> Option<(String, usize)> {
    let bytes: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
    let end = bytes.iter().position(|&byte| byte == 0)?;
    let text = String::from_utf8_lossy(&bytes[..end]).into_owned();
    Some((text, end / 4 + 1))
}

/// Whether `spirv` contains any fragment-discarding instruction (`OpKill`,
/// `OpTerminateInvocation`, or `OpDemoteToHelperInvocation`).
///
/// Returns `false` if `spirv` cannot be read as SPIR-V.
pub(crate) fn discards(spirv: &[u8]) -> bool {
    let Some(words) = words(spirv) else {
        return false;
    };
    for instruction in instructions(&words) {
        let Some((_, opcode, _)) = instruction else {
            return false;
        };
        if matches!(
            opcode,
            OP_KILL | OP_TERMINATE_INVOCATION | OP_DEMOTE_TO_HELPER_INVOCATION
        ) {
            return true;
        }
    }
    false
}

/// The capabilities `spirv` declares.
#[cfg(test)]
pub(super) fn capabilities(spirv: &[u8]) -> Vec<u32> {
    Module::read(spirv).expect("SPIR-V").capabilities
}

/// The locations `spirv`'s fragment shaders return, in order.
#[cfg(test)]
pub(super) fn fragment_locations(spirv: &[u8]) -> Vec<u32> {
    let module = Module::read(spirv).expect("SPIR-V");
    let outputs: HashSet<u32> = (module.variables.iter())
        .filter(|variable| variable.storage == OUTPUT)
        .map(|variable| variable.id)
        .collect();
    let fragments = (module.entry_points.iter()).filter(|entry| entry.model == FRAGMENT);
    let mut locations: Vec<u32> = fragments
        .flat_map(|entry| entry.interface.iter())
        .filter(|id| outputs.contains(id))
        .filter_map(|&id| module.decoration(id, LOCATION))
        .collect();
    locations.sort_unstable();
    locations
}

/// The IDs of `spirv`'s sampled images. Each comes with whether it's decorated NonUniform, and
/// whether its image or sampler is.
#[cfg(test)]
pub(super) fn sampled_images(spirv: &[u8]) -> Vec<(u32, bool, bool)> {
    let words = words(spirv).expect("SPIR-V");
    let (mut non_uniform, mut sampled) = (HashSet::new(), Vec::new());
    for instruction in instructions(&words) {
        match instruction.expect("an instruction that can be read") {
            (_, OP_DECORATE, &[id, NON_UNIFORM]) => {
                non_uniform.insert(id);
            }
            (_, OP_SAMPLED_IMAGE, &[_, id, image, sampler]) => sampled.push([id, image, sampler]),
            _ => {}
        }
    }
    let decorated = |[id, image, sampler]: [u32; 3]| {
        let of = non_uniform.contains(&image) || non_uniform.contains(&sampler);
        (id, non_uniform.contains(&id), of)
    };
    sampled.into_iter().map(decorated).collect()
}

/// Each index `spirv` takes into the bindless set, in order, as `(array, bound, non_uniform)`.
///
/// `array` names the variable an access chain indexes, at set 0, binding 0 or 1. `bound` is the
/// count the index is bounded by, if it's an `OpSelect` keeping the index where `OpULessThan` finds
/// it under the count, and a constant 0 elsewhere. `non_uniform` is whether the index the chain
/// takes is decorated `NonUniform`.
#[cfg(test)]
pub(super) fn bindless_indices(spirv: &[u8]) -> Vec<(String, Option<u32>, bool)> {
    let words = words(spirv).expect("SPIR-V");
    let (mut names, mut sets, mut bindings) = (HashMap::new(), HashMap::new(), HashMap::new());
    let (mut constants, mut less, mut selects) = (HashMap::new(), HashMap::new(), HashMap::new());
    let (mut non_uniform, mut chains) = (HashSet::new(), Vec::new());
    for instruction in instructions(&words) {
        match instruction.expect("an instruction that can be read") {
            (_, OP_NAME, &[id, ref name @ ..]) => {
                names.insert(id, string(name).expect("a name").0);
            }
            (_, OP_DECORATE, &[id, DESCRIPTOR_SET, set]) => {
                sets.insert(id, set);
            }
            (_, OP_DECORATE, &[id, BINDING, binding]) => {
                bindings.insert(id, binding);
            }
            (_, OP_DECORATE, &[id, NON_UNIFORM]) => {
                non_uniform.insert(id);
            }
            (_, OP_CONSTANT, &[_, id, value]) => {
                constants.insert(id, value);
            }
            (_, OP_U_LESS_THAN, &[_, id, index, count]) => {
                less.insert(id, (index, count));
            }
            (_, OP_SELECT, &[_, id, condition, kept, other]) => {
                selects.insert(id, (condition, kept, other));
            }
            (_, OP_ACCESS_CHAIN | OP_IN_BOUNDS_ACCESS_CHAIN, &[_, _, base, index, ..]) => {
                chains.push((base, index));
            }
            _ => {}
        }
    }
    let bound = |index| {
        let &(condition, kept, other) = selects.get(&index)?;
        let &(compared, count) = less.get(&condition)?;
        let zero = constants.get(&other) == Some(&0);
        (compared == kept && zero).then(|| constants.get(&count).copied())?
    };
    (chains.into_iter())
        .filter(|(base, _)| sets.get(base) == Some(&0) && matches!(bindings.get(base), Some(0 | 1)))
        .map(|(base, index)| {
            let array = names.get(&base).cloned().unwrap_or_default();
            (array, bound(index), non_uniform.contains(&index))
        })
        .collect()
}

/// How many of `spirv`'s pointer types point into buffer memory at a pointer. A shader makes one
/// when it reaches into a buffer for a pointer the buffer holds, rather than loading the whole.
#[cfg(test)]
pub(super) fn buffer_pointers_to_pointers(spirv: &[u8]) -> usize {
    let words = words(spirv).expect("SPIR-V");
    let (mut pointers, mut into_buffers) = (HashSet::new(), Vec::new());
    for instruction in instructions(&words) {
        if let (_, OP_TYPE_POINTER, &[id, storage, pointee]) =
            instruction.expect("an instruction that can be read")
        {
            pointers.insert(id);
            if storage == PHYSICAL_STORAGE_BUFFER {
                into_buffers.push(pointee);
            }
        }
    }
    (into_buffers.iter())
        .filter(|pointee| pointers.contains(pointee))
        .count()
}

/// How many struct types `spirv` reaches in buffer memory hold a pointer, as a member or in a
/// struct or array they hold.
#[cfg(test)]
pub(super) fn buffer_structs_holding_pointers(spirv: &[u8]) -> usize {
    let words = words(spirv).expect("SPIR-V");
    let (mut pointers, mut into_buffers) = (HashSet::new(), Vec::new());
    // The types each struct and array holds.
    let mut holds = HashMap::new();
    for instruction in instructions(&words) {
        match instruction.expect("an instruction that can be read") {
            (_, OP_TYPE_POINTER, &[id, storage, pointee]) => {
                pointers.insert(id);
                if storage == PHYSICAL_STORAGE_BUFFER {
                    into_buffers.push(pointee);
                }
            }
            (_, OP_TYPE_STRUCT, &[id, ref members @ ..]) => {
                holds.insert(id, members.to_vec());
            }
            (_, OP_TYPE_ARRAY | OP_TYPE_RUNTIME_ARRAY, &[id, element, ..]) => {
                holds.insert(id, vec![element]);
            }
            _ => {}
        }
    }
    fn holds_pointer(ty: u32, holds: &HashMap<u32, Vec<u32>>, pointers: &HashSet<u32>) -> bool {
        (holds.get(&ty).into_iter().flatten())
            .any(|&held| pointers.contains(&held) || holds_pointer(held, holds, pointers))
    }
    (into_buffers.iter())
        .filter(|&&pointee| holds_pointer(pointee, &holds, &pointers))
        .count()
}

/// How many stores through a buffer pointer `entry` in `spirv` makes, and how many of them sit in a
/// block that returns rather than branching into a merge block.
#[cfg(test)]
pub(super) fn buffer_stores_in_return_block(spirv: &[u8], entry: &str) -> (usize, usize, usize) {
    const OP_COPY_MEMORY: u32 = 63;
    const OP_COPY_MEMORY_SIZED: u32 = 64;
    const OP_LABEL: u32 = 248;
    let words = words(spirv).expect("SPIR-V");
    let mut target = None;
    let mut buffer_pointers = HashSet::new();
    let mut types = HashMap::new();
    let mut in_entry = false;
    let mut block_stores = 0;
    let (mut total, mut returning, mut returns) = (0, 0, 0);
    for instruction in instructions(&words) {
        let (_, opcode, operands) = instruction.expect("an instruction that can be read");
        match (opcode, operands) {
            (OP_ENTRY_POINT, &[_, function, ref rest @ ..]) => {
                if string(rest).is_some_and(|(name, _)| name == entry) {
                    target = Some(function);
                }
            }
            (OP_TYPE_POINTER, &[id, PHYSICAL_STORAGE_BUFFER, _]) => {
                buffer_pointers.insert(id);
            }
            (OP_VARIABLE, &[ty, id, ..]) => {
                types.insert(id, ty);
            }
            (OP_FUNCTION, &[_, id, ..]) => {
                in_entry = Some(id) == target;
                block_stores = 0;
            }
            (OP_FUNCTION_END, _) => {
                in_entry = false;
            }
            (OP_LABEL, _) if in_entry => {
                block_stores = 0;
            }
            (
                OP_STORE | OP_ATOMIC_STORE | OP_COPY_MEMORY | OP_COPY_MEMORY_SIZED,
                &[pointer, ..],
            ) if in_entry => {
                if types
                    .get(&pointer)
                    .is_some_and(|ty| buffer_pointers.contains(ty))
                {
                    total += 1;
                    block_stores += 1;
                }
            }
            (_, &[_, _, pointer, ..]) if in_entry && is_atomic(opcode) => {
                if types
                    .get(&pointer)
                    .is_some_and(|ty| buffer_pointers.contains(ty))
                {
                    total += 1;
                    block_stores += 1;
                }
            }
            (OP_RETURN, _) if in_entry => {
                returning += block_stores;
                returns += 1;
            }
            (_, &[ty, id, ..]) if MAKES_VALUES.contains(&opcode) => {
                types.insert(id, ty);
            }
            _ => {}
        }
    }
    (total, returning, returns)
}

/// How many ray queries `spirv` declares, and how many of its functions' parameters are or point
/// at one: a query passed to a function rather than inlined.
#[cfg(test)]
pub(super) fn ray_queries(spirv: &[u8]) -> (usize, usize) {
    let words = words(spirv).expect("SPIR-V");
    let (mut queries, mut pointers) = (HashSet::new(), HashSet::new());
    let (mut declared, mut passed) = (0, 0);
    // Types come before what uses them, as SPIR-V's layout has them.
    for instruction in instructions(&words) {
        match instruction.expect("an instruction that can be read") {
            (_, OP_TYPE_RAY_QUERY, &[id]) => {
                queries.insert(id);
            }
            (_, OP_TYPE_POINTER, &[id, _, pointee]) if queries.contains(&pointee) => {
                pointers.insert(id);
            }
            (_, OP_VARIABLE, &[ty, ..]) if pointers.contains(&ty) => declared += 1,
            (_, OP_FUNCTION_PARAMETER, &[ty, _])
                if queries.contains(&ty) || pointers.contains(&ty) =>
            {
                passed += 1;
            }
            _ => {}
        }
    }
    (declared, passed)
}

/// The lengths of the constant arrays `spirv` copies into variables, by a store or as their
/// initial values: a table made again by each function, or each read, that holds it.
#[cfg(test)]
pub(super) fn copied_constant_arrays(spirv: &[u8]) -> Vec<u32> {
    let words = words(spirv).expect("SPIR-V");
    let (mut constants, mut lengths, mut arrays) = (HashMap::new(), HashMap::new(), HashMap::new());
    let mut copied = Vec::new();
    // Types and constants come before what uses them, as SPIR-V's layout has them.
    for instruction in instructions(&words) {
        match instruction.expect("an instruction that can be read") {
            (_, OP_CONSTANT, &[_, id, value, ..]) => {
                constants.insert(id, value);
            }
            (_, OP_TYPE_ARRAY, &[id, _, length]) => {
                if let Some(&length) = constants.get(&length) {
                    lengths.insert(id, length);
                }
            }
            (_, OP_CONSTANT_COMPOSITE, &[ty, id, ..]) => {
                if let Some(&length) = lengths.get(&ty) {
                    arrays.insert(id, length);
                }
            }
            (_, OP_STORE, &[_, object, ..]) | (_, OP_VARIABLE, &[_, _, _, object]) => {
                if let Some(&length) = arrays.get(&object) {
                    copied.push(length);
                }
            }
            _ => {}
        }
    }
    copied
}

#[cfg(test)]
mod tests {
    use std::mem::offset_of;
    use std::path::Path;

    use gg_gpu::Blend;

    use super::*;
    use crate::codes;
    use crate::mesh::Push;
    use crate::shader::{Shaders, Types, compile_shader};

    #[test]
    fn sampled_images_of_non_uniform_images_or_samplers_are_non_uniform() {
        let module = |instructions: &[[u32; 3]], samples: &[[u32; 5]]| {
            let header = [MAGIC, 0x0001_0500, 0, 64, 0];
            let body = instructions
                .as_flattened()
                .iter()
                .chain(samples.as_flattened());
            let words = header.iter().chain(body);
            words
                .flat_map(|word| word.to_le_bytes())
                .collect::<Vec<_>>()
        };
        let decorate = |id| [(3 << 16) | OP_DECORATE, id, NON_UNIFORM];
        let sample = |id, image, sampler| [(5 << 16) | OP_SAMPLED_IMAGE, 1, id, image, sampler];
        // Image 10 and sampler 21 are non-uniform. Image 11 and sampler 20 aren't. Sampled image
        // 33 is decorated already.
        let samples = [
            sample(30, 10, 20),
            sample(31, 11, 21),
            sample(32, 11, 20),
            sample(33, 10, 21),
        ];
        let spirv = module(&[decorate(10), decorate(21), decorate(33)], &samples);
        let decorated = decorate_non_uniform(spirv.clone());
        let sampled = [
            (30, true, true),
            (31, true, true),
            (32, false, false),
            (33, true, true),
        ];
        assert_eq!(sampled_images(&decorated), sampled);
        // After the first NonUniform decoration, among the others.
        let expected = [
            decorate(10),
            decorate(30),
            decorate(31),
            decorate(21),
            decorate(33),
        ];
        assert_eq!(decorated, module(&expected, &samples));
        // What it can't read stays as it is: an instruction cut short, one of no words, bytes that
        // aren't whole words, and what isn't SPIR-V.
        let mut empty = spirv.clone();
        empty.splice(20..20, [0; 4]);
        let unreadable = [
            spirv[..spirv.len() - 4].to_vec(),
            empty,
            spirv[..spirv.len() - 1].to_vec(),
            b"not SPIR-V but words".to_vec(),
        ];
        for bytes in unreadable {
            assert_eq!(decorate_non_uniform(bytes.clone()), bytes);
        }
    }

    /// Each index into the bindless set is bounded by its array's count, in its own type, and is
    /// `NonUniform` where it was. A module without a bool type gets one. What the pass can't bound
    /// is refused, and a module without indices into the set stays as it is.
    #[test]
    fn indices_into_the_bindless_set_are_bounded_or_refused() {
        let module = |bound: u32, instructions: &[Vec<u32>]| -> Vec<u8> {
            let mut words = vec![MAGIC, 0x0001_0500, 0, bound, 0];
            for instruction in instructions {
                let (opcode, operands) = instruction.split_first().expect("an opcode");
                words.push(((1 + operands.len() as u32) << 16) | opcode);
                words.extend_from_slice(operands);
            }
            words.iter().flat_map(|word| word.to_le_bytes()).collect()
        };
        let bound = |spirv: Vec<u8>| bound_indices(spirv, 65_536, 10);
        // A signed and an unsigned integer, 1 and 2, and a float, 3. A cube image of floats, 4,
        // and a sampler, 5. Arrays of them, 6 and 7, and pointers to the arrays and to their
        // elements, 8 to 11. An unsigned constant 3, 12, and the arrays' variables, 13 and 14.
        // Index 19, decorated NonUniform, is signed.
        let globals = vec![
            vec![OP_DECORATE, 19, NON_UNIFORM],
            vec![OP_TYPE_INT, 1, 32, 1],
            vec![OP_TYPE_INT, 2, 32, 0],
            vec![OP_TYPE_FLOAT, 3, 32],
            vec![OP_TYPE_IMAGE, 4, 3, DIM_CUBE, 0, 0, 0, 1, 0],
            vec![OP_TYPE_SAMPLER, 5],
            vec![OP_TYPE_RUNTIME_ARRAY, 6, 4],
            vec![OP_TYPE_RUNTIME_ARRAY, 7, 5],
            vec![OP_TYPE_POINTER, 8, UNIFORM_CONSTANT, 6],
            vec![OP_TYPE_POINTER, 9, UNIFORM_CONSTANT, 7],
            vec![OP_TYPE_POINTER, 10, UNIFORM_CONSTANT, 4],
            vec![OP_TYPE_POINTER, 11, UNIFORM_CONSTANT, 5],
            vec![OP_CONSTANT, 2, 12, 3],
            vec![OP_VARIABLE, 8, 13, UNIFORM_CONSTANT],
            vec![OP_VARIABLE, 9, 14, UNIFORM_CONSTANT],
        ];
        let function = |body: &[Vec<u32>]| {
            let mut function = vec![vec![OP_FUNCTION, 15, 17, 0, 16], vec![OP_UNDEF, 1, 19]];
            function.extend_from_slice(body);
            function.extend([vec![OP_RETURN], vec![OP_FUNCTION_END]]);
            function
        };
        // A texture by the index, then samplers by the constant and by the index.
        let chains = [
            vec![OP_ACCESS_CHAIN, 10, 20, 13, 19],
            vec![OP_IN_BOUNDS_ACCESS_CHAIN, 11, 21, 14, 12],
            vec![OP_ACCESS_CHAIN, 11, 22, 14, 19],
        ];
        // From the bound, 23: the bool type, then each chain's constants as first needed, its
        // comparison and its selection.
        let mut expected = vec![
            globals[0].clone(),
            vec![OP_DECORATE, 27, NON_UNIFORM],
            vec![OP_DECORATE, 34, NON_UNIFORM],
        ];
        expected.extend_from_slice(&globals[1..]);
        expected.extend([
            vec![OP_TYPE_BOOL, 23],
            vec![OP_CONSTANT, 1, 24, 65_536],
            vec![OP_CONSTANT, 1, 25, 0],
            vec![OP_CONSTANT, 2, 28, 10],
            vec![OP_CONSTANT, 2, 29, 0],
            vec![OP_CONSTANT, 1, 32, 10],
        ]);
        expected.extend(function(&[
            vec![OP_U_LESS_THAN, 23, 26, 19, 24],
            vec![OP_SELECT, 1, 27, 26, 19, 25],
            vec![OP_ACCESS_CHAIN, 10, 20, 13, 27],
            vec![OP_U_LESS_THAN, 23, 30, 12, 28],
            vec![OP_SELECT, 2, 31, 30, 12, 29],
            vec![OP_IN_BOUNDS_ACCESS_CHAIN, 11, 21, 14, 31],
            vec![OP_U_LESS_THAN, 23, 33, 19, 32],
            vec![OP_SELECT, 1, 34, 33, 19, 25],
            vec![OP_ACCESS_CHAIN, 11, 22, 14, 34],
        ]));
        let expected = module(35, &expected);
        let unbounded = module(23, &[globals.clone(), function(&chains)].concat());
        assert_eq!(bound(unbounded), Ok(expected.clone()));
        // A module with a bool type, 23, takes its own: the same words, its type last before the
        // function.
        let boolean = vec![vec![OP_TYPE_BOOL, 23]];
        let with_bool = [globals.clone(), boolean, function(&chains)].concat();
        assert_eq!(bound(module(24, &with_bool)), Ok(expected));

        // A chain of no index, which copies a pointer into the set, and no chains.
        for body in [vec![vec![OP_ACCESS_CHAIN, 10, 20, 13]], Vec::new()] {
            let unchanged = module(23, &[globals.clone(), function(&body)].concat());
            assert_eq!(bound(unchanged.clone()), Ok(unchanged));
        }
        let refusal = |bound_at: u32, body: &[Vec<u32>]| {
            let spirv = module(bound_at, &[globals.clone(), function(body)].concat());
            bound(spirv).expect_err("refused")
        };
        let says = |refusal: String, way: &str| {
            assert!(refusal.contains(way), "doesn't say {way:?}: {refusal}");
        };
        let more = "textures other than by one index";
        let offset = [vec![OP_PTR_ACCESS_CHAIN, 10, 20, 13, 19]];
        says(refusal(23, &offset), more);
        let twice = [vec![OP_ACCESS_CHAIN, 10, 20, 13, 19, 19]];
        says(refusal(23, &twice), more);
        // An index of the float.
        let float = [vec![OP_UNDEF, 3, 20], vec![OP_ACCESS_CHAIN, 11, 21, 14, 20]];
        let not_integer = "samplers by %20, which isn't a 32-bit integer";
        says(refusal(23, &float), not_integer);
        says(refusal(MOST_BOUND - 1, &chains), "too many IDs");
        let unreadable = bound(b"not SPIR-V but words".to_vec());
        says(unreadable.expect_err("refused"), "isn't SPIR-V");

        // A 2D texture access without pre-existing binding 3 injects the binding-3 slot table,
        // appends it to `OpEntryPoint`, remaps the signed index through `OpArrayLength` + `OpLoad`,
        // clamps to `65_536`, and preserves `NonUniform`.
        let mut globals_2d = vec![
            vec![
                OP_ENTRY_POINT,
                FRAGMENT,
                17,
                u32::from_le_bytes(*b"frag"),
                u32::from_le_bytes(*b"ment"),
                u32::from_le_bytes(*b"_mai"),
                u32::from_le_bytes(*b"n\0\0\0"),
            ],
            vec![OP_DECORATE, 13, DESCRIPTOR_SET, 0],
            vec![OP_DECORATE, 13, BINDING, 0],
        ];
        globals_2d.extend(globals.clone());
        globals_2d[7] = vec![OP_TYPE_IMAGE, 4, 3, DIM_2D, 0, 0, 0, 1, 0];
        let spirv_2d = module(23, &[globals_2d, function(&[chains[0].clone()])].concat());
        let patched_2d = bound(spirv_2d).expect("2D texture patched");
        let parsed = Module::read(&patched_2d).expect("valid SPIR-V");
        let slots_var = parsed
            .variables
            .iter()
            .find(|v| {
                v.storage == STORAGE_BUFFER
                    && parsed.decoration(v.id, DESCRIPTOR_SET) == Some(0)
                    && parsed.decoration(v.id, BINDING) == Some(3)
            })
            .expect("binding 3 variable injected");
        assert!(parsed.decoration(slots_var.id, NON_WRITABLE).is_some());
        assert!(
            parsed.entry_points[0].interface.contains(&slots_var.id),
            "entry point lists binding 3 variable"
        );
        assert_eq!(
            bindless_indices(&patched_2d),
            ["".to_owned()].map(|n| (n, Some(65_536), true))
        );
    }

    /// A game's shader whose indices into the bindless set can't be bounded breaks the contract,
    /// and takes no handle. It's `textured.slang` indexing its textures by their own variable.
    #[test]
    fn a_shader_whose_indices_cant_be_bounded_is_refused() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/shaders/textured.slang");
        let (spirv, _) = compile_shader("textured", &path).expect("compiles");
        let mut words = words(&spirv).expect("SPIR-V");
        let (textures, chain) = {
            let mut read = instructions(&words).map(|instruction| instruction.expect("readable"));
            let textures = read.find_map(|instruction| match instruction {
                (_, OP_NAME, &[id, ref name @ ..]) => (string(name)?.0 == "textures").then_some(id),
                _ => None,
            });
            let textures = textures.expect("the textures' name");
            let chain = read.find_map(|instruction| match instruction {
                (at, OP_ACCESS_CHAIN, &[_, _, base, _]) => (base == textures).then_some(at),
                _ => None,
            });
            (textures, chain.expect("a chain into the textures"))
        };
        words[chain + 4] = textures;
        let spirv = words.iter().flat_map(|word| word.to_le_bytes()).collect();
        let (mut shaders, blend) = (Shaders::default(), Blend::Opaque);
        let added = shaders.add_compiled::<[f32; 5], [u32; 2]>("textured", &path, spirv, blend);
        let error = added.expect_err("refused");
        assert_eq!(error.code(), codes::RENDERER_SHADER_MISMATCH);
        let (message, why) = (error.to_string(), "which isn't a 32-bit integer");
        assert!(message.contains(why), "{message}");
        assert!(shaders.sources().is_empty());
    }

    #[test]
    fn what_isnt_spirv_breaks_the_contract_rather_than_passing() {
        let types = Types::of::<[f32; 3], ()>();
        // A bound past SPIR-V's limit.
        let unbounded = [MAGIC, 0x0001_0500, 0, MOST_BOUND + 1, 0];
        let unbounded: Vec<u8> = unbounded
            .iter()
            .flat_map(|word| word.to_le_bytes())
            .collect();
        for bytes in [
            &b"not SPIR-V but words"[..],
            &[],
            &MAGIC.to_le_bytes(),
            &unbounded,
        ] {
            assert_eq!(
                breaches(bytes, &types),
                ["it isn't SPIR-V the engine can read"]
            );
        }
    }

    /// Types without end break the contract rather than exhausting the check's stack, time or
    /// memory.
    ///
    /// These are types holding themselves, laying out more fields than the check reads, or with
    /// fields past 32-bit offsets. Invalid SPIR-V can declare them. They're tested as a shader's
    /// parameters, and as the arrays of a resource it binds.
    #[test]
    fn types_without_end_break_the_contract_rather_than_hanging() {
        let types = Types::of::<[f32; 3], [f32; 4]>();
        let module = |instructions: &[Vec<u32>]| {
            let mut words = vec![MAGIC, 0x0001_0500, 0, 64, 0];
            for instruction in instructions {
                let (opcode, operands) = instruction.split_first().expect("an opcode");
                words.push(((1 + operands.len() as u32) << 16) | opcode);
                words.extend_from_slice(operands);
            }
            words
                .iter()
                .flat_map(|word| word.to_le_bytes())
                .collect::<Vec<u8>>()
        };
        // The push constants are struct 12. Its fifth member (the parameters' place) is the address
        // of type 10, which `types_` declare. Besides these are a float, 1, and a uint constant, 3,
        // of `length`.
        let params = offset_of!(Push, params) as u32;
        let breaches_of = |length: u32, types_: &[Vec<u32>]| {
            let mut instructions = vec![
                vec![OP_TYPE_FLOAT, 1, 32],
                vec![OP_TYPE_INT, 2, 32, 0],
                vec![OP_CONSTANT, 2, 3, length],
                vec![OP_TYPE_POINTER, 11, PHYSICAL_STORAGE_BUFFER, 10],
                vec![OP_TYPE_STRUCT, 12, 11, 11, 11, 11, 11],
                vec![OP_MEMBER_DECORATE, 12, 4, OFFSET, params],
                vec![OP_TYPE_POINTER, 13, PUSH_CONSTANT, 12],
                vec![OP_VARIABLE, 13, 14, PUSH_CONSTANT],
            ];
            instructions.extend_from_slice(types_);
            breaches(&module(&instructions), &types)
        };
        let says = |breaches: Vec<String>, way: &str| {
            let said = breaches.iter().any(|breach| breach.contains(way));
            assert!(said, "doesn't say {way:?}: {breaches:#?}");
        };
        let nested = "its parameters, %10, hold types nested more than 64 deep";
        let holds_itself = [
            vec![OP_TYPE_STRUCT, 10, 10],
            vec![OP_MEMBER_DECORATE, 10, 0, OFFSET, 0],
        ];
        says(breaches_of(3, &holds_itself), nested);
        says(breaches_of(3, &[vec![OP_TYPE_ARRAY, 10, 10, 3]]), nested);
        // 2^32 - 1 floats, and three 2 GiB apart.
        says(
            breaches_of(u32::MAX, &[vec![OP_TYPE_ARRAY, 10, 1, 3]]),
            "its parameters, %10, hold more than 1048576 fields",
        );
        let apart = [
            vec![OP_TYPE_ARRAY, 10, 1, 3],
            vec![OP_DECORATE, 10, ARRAY_STRIDE, 1 << 31],
        ];
        says(
            breaches_of(3, &apart),
            "its parameters, %10, hold fields past 4 GiB",
        );
        // Parameters of a float, and a resource of an array that's its own element.
        let resource = [
            vec![OP_TYPE_FLOAT, 10, 32],
            vec![OP_TYPE_ARRAY, 20, 20, 3],
            vec![OP_TYPE_POINTER, 21, UNIFORM_CONSTANT, 20],
            vec![OP_VARIABLE, 21, 22, UNIFORM_CONSTANT],
        ];
        says(
            breaches_of(3, &resource),
            "it binds a resource, %22, outside the descriptor sets",
        );
    }

    #[test]
    fn discards_detects_discarding_opcodes_and_built_shaders() {
        let module = |opcodes: &[u32]| -> Vec<u8> {
            let mut words = vec![MAGIC, 0x0001_0500, 0, 16, 0];
            for &opcode in opcodes {
                words.push((1 << 16) | opcode);
            }
            words.iter().flat_map(|w| w.to_le_bytes()).collect()
        };
        assert!(!discards(&module(&[OP_RETURN])));
        assert!(discards(&module(&[OP_KILL])));
        assert!(discards(&module(&[OP_TERMINATE_INVOCATION])));
        assert!(discards(&module(&[OP_DEMOTE_TO_HELPER_INVOCATION])));
        assert!(!discards(b"not spirv"));
        assert!(
            discards(crate::model::MASKED_SPIRV),
            "model_masked discards"
        );
        assert!(discards(crate::sprite::CUT_SPIRV), "sprite_cut discards");
        assert!(
            !discards(crate::model::OPAQUE_SPIRV),
            "opaque model does not discard"
        );
        let flat = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/shaders/flat_color.slang");
        let (spirv, _) = compile_shader("flat_color", &flat).expect("flat_color compiles");
        assert!(!discards(&spirv), "flat_color does not discard");
    }
}
