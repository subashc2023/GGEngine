//! Which addresses a compute kernel writes through, and which it reads back, by its SPIR-V.
//!
//! No validation layer checks what shaders do through addresses, so tests check two rules by this:
//!
//! - A pass declares a buffer as written where its kernel writes it, or later passes race it. GPU
//!   tests check it of each address among the push constants, as a pass sets them
//!   ([`Compute::push_constants`](crate::Compute::push_constants)).
//! - A kernel that loads what its own dispatch wrote does so by volatile loads and stores, as
//!   [`QUICK_LOADS`](crate::QUICK_LOADS) asks. A test of gg-renderer's lists the kernels that both
//!   load and write a buffer by plain ones, which somebody has read.
//!
//! An address is told by where the kernel gets it: from the push constants, or from what lies at an
//! address got so. Two members that hold one address count as two.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ffi::CStr;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};

// SPIR-V's opcodes and enumerants, by its specification.
const ENTRY_POINT: u32 = 15;
const TYPE_POINTER: u32 = 32;
const CONSTANT: u32 = 43;
const FUNCTION: u32 = 54;
const PARAMETER: u32 = 55;
const FUNCTION_END: u32 = 56;
const CALL: u32 = 57;
const VARIABLE: u32 = 59;
const LOAD: u32 = 61;
const STORE: u32 = 62;
const MEMBER_DECORATE: u32 = 72;
const COMPOSITE_CONSTRUCT: u32 = 80;
const COMPOSITE_EXTRACT: u32 = 81;
const SELECT: u32 = 169;
const ATOMIC_LOAD: u32 = 227;
const ATOMIC_STORE: u32 = 228;
const PHI: u32 = 245;
const RETURN_VALUE: u32 = 254;
const GL_COMPUTE: u32 = 5;
const PUSH_CONSTANT: u32 = 9;
const PHYSICAL_STORAGE_BUFFER: u32 = 5349;
const OFFSET: u32 = 35;
const VOLATILE: u32 = 1;

/// The members taken, outermost first, to a value in what holds it. [`ANY`] is an element by a number
/// that isn't constant.
type Members = Vec<u32>;
const ANY: u32 = u32::MAX;
/// In a [`Members`] from the push constants: what lies at the address reached so far.
const AT: u32 = u32::MAX - 1;

/// How deep addresses are followed through memory: those past it aren't known.
const DEEPEST: usize = 4;

/// What a kernel does through addresses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Kernel {
    /// Its entry point's name.
    pub name: String,
    /// The byte offsets, among the push constants, of the addresses it writes through.
    pub writes: Vec<u32>,
    /// How many addresses it both writes and loads through, by any load or store that isn't volatile.
    /// Those it gets in ways this can't follow count as one.
    pub reads_back: usize,
}

/// What `spirv`'s kernels do through addresses, or of the one named `only`.
///
/// # Panics
///
/// - `spirv` isn't SPIR-V.
pub fn kernels(spirv: &[u8], only: Option<&str>) -> Vec<Kernel> {
    let (words, []) = spirv.as_chunks::<4>() else {
        panic!("SPIR-V is whole words");
    };
    let words: Vec<u32> = words.iter().map(|&word| u32::from_le_bytes(word)).collect();
    let module = Module::read(&words);
    let entries = module.entries.iter();
    entries
        .filter(|(name, _)| only.is_none_or(|only| only == name))
        .map(|(name, function)| module.kernel(name, *function))
        .collect()
}

/// Whether pipelines made from here on tell what their kernels write, as [`crate::harness::begin`] asks.
pub(crate) static CHECKED: AtomicBool = AtomicBool::new(false);

/// [`Kernel::writes`] of the kernel `entry` of `spirv` where they're [`CHECKED`], or else none.
///
/// Read once a process, as most tests make the renderer's pipelines anew.
pub(crate) fn checked_writes(spirv: &[u8], entry: &CStr) -> &'static [u32] {
    static READ: Mutex<Option<HashMap<u64, &'static [u32]>>> = Mutex::new(None);
    if !CHECKED.load(Ordering::Relaxed) {
        return &[];
    }
    let mut hasher = DefaultHasher::new();
    (spirv, entry).hash(&mut hasher);
    let mut read = READ.lock().unwrap_or_else(PoisonError::into_inner);
    let read = read.get_or_insert_default();
    read.entry(hasher.finish()).or_insert_with(|| {
        let mut kernels = kernels(spirv, entry.to_str().ok());
        kernels.pop().map_or(&[], |kernel| kernel.writes.leak())
    })
}

/// An instruction: its opcode, and its operands' words.
struct Instruction<'w> {
    opcode: u32,
    operands: &'w [u32],
}

struct Module<'w> {
    instructions: Vec<Instruction<'w>>,
    /// The compute entry points: each one's name and function.
    entries: Vec<(String, u32)>,
    /// Where each value is made, by its ID.
    made: HashMap<u32, usize>,
    /// Each function's instructions.
    functions: HashMap<u32, Range<usize>>,
    constants: HashMap<u32, u32>,
    /// The types that point into memory by address.
    addresses: HashSet<u32>,
    /// What each pointer type points at.
    pointees: HashMap<u32, u32>,
    /// The byte offset of each struct's member.
    offsets: HashMap<(u32, u32), u32>,
}

/// Whether `opcode` makes a value whose type and ID come first, of those read here.
fn makes(opcode: u32) -> bool {
    matches!(
        opcode,
        1 | CONSTANT..=46
            | FUNCTION
            | PARAMETER
            | CALL
            | VARIABLE
            | LOAD
            | 65..=70
            | 79..=84
            | 109..=205
            | ATOMIC_LOAD
            | 229..=242
            | PHI
            | 400
    )
}

/// Whether `opcode` is an atomic that writes and answers what was there.
fn exchanges(opcode: u32) -> bool {
    matches!(opcode, 229..=242 | 5614 | 5615 | 6035)
}

impl<'w> Module<'w> {
    fn read(words: &'w [u32]) -> Self {
        let mut module = Self {
            instructions: Vec::new(),
            entries: Vec::new(),
            made: HashMap::new(),
            functions: HashMap::new(),
            constants: HashMap::new(),
            addresses: HashSet::new(),
            pointees: HashMap::new(),
            offsets: HashMap::new(),
        };
        // Past the header.
        let mut at = 5;
        let mut function = (0, 0);
        while at < words.len() {
            let (length, opcode) = ((words[at] >> 16) as usize, words[at] & 0xffff);
            assert!(length > 0, "an instruction of SPIR-V has a length");
            let operands = &words[at + 1..at + length];
            let here = module.instructions.len();
            match (opcode, operands) {
                (ENTRY_POINT, &[GL_COMPUTE, function, ref rest @ ..]) => {
                    let bytes = rest.iter().flat_map(|word| word.to_le_bytes());
                    let name: Vec<u8> = bytes.take_while(|&byte| byte != 0).collect();
                    let name = String::from_utf8_lossy(&name).into_owned();
                    module.entries.push((name, function));
                }
                (MEMBER_DECORATE, &[ty, member, OFFSET, offset]) => {
                    module.offsets.insert((ty, member), offset);
                }
                (TYPE_POINTER, &[id, storage, pointee]) => {
                    module.pointees.insert(id, pointee);
                    if storage == PHYSICAL_STORAGE_BUFFER {
                        module.addresses.insert(id);
                    }
                }
                (CONSTANT, &[_, id, value, ..]) => {
                    module.constants.insert(id, value);
                }
                (FUNCTION, &[_, id, ..]) => function = (id, here),
                (FUNCTION_END, _) => {
                    module.functions.insert(function.0, function.1..here);
                }
                _ => {}
            }
            if makes(opcode) {
                module.made.insert(operands[1], here);
            }
            module.instructions.push(Instruction { opcode, operands });
            at += length;
        }
        module
    }

    /// The instructions of `entry` and of what it calls.
    fn reached(&self, entry: u32) -> Vec<&Instruction<'w>> {
        let (mut seen, mut next) = (HashSet::from([entry]), vec![entry]);
        let mut reached = Vec::new();
        while let Some(function) = next.pop() {
            for instruction in &self.instructions[self.functions[&function].clone()] {
                if instruction.opcode == CALL && seen.insert(instruction.operands[2]) {
                    next.push(instruction.operands[2]);
                }
                reached.push(instruction);
            }
        }
        reached
    }

    fn kernel(&self, name: &str, entry: u32) -> Kernel {
        let from = Sources::new(self, entry);
        // By where the address comes from: whether it's loaded, written, and either plainly.
        let mut uses: BTreeMap<Option<Members>, [bool; 3]> = BTreeMap::new();
        for instruction in &from.reached {
            let (pointer, does, access) = match (instruction.opcode, instruction.operands) {
                (LOAD, &[_, _, pointer, ref access @ ..]) => (pointer, 0, access.first()),
                (ATOMIC_LOAD, &[_, _, pointer, ..]) => (pointer, 0, Some(&VOLATILE)),
                (STORE, &[pointer, _, ref access @ ..]) => (pointer, 1, access.first()),
                (ATOMIC_STORE, &[pointer, ..]) => (pointer, 1, Some(&VOLATILE)),
                (opcode, &[_, _, pointer, ..]) if exchanges(opcode) => {
                    (pointer, 1, Some(&VOLATILE))
                }
                _ => continue,
            };
            if !self.is_address(pointer) {
                continue;
            }
            for source in from.address(pointer, 0) {
                let used = uses.entry(source).or_default();
                used[does] = true;
                used[2] |= access.is_none_or(|access| access & VOLATILE == 0);
            }
        }
        let written = uses.iter().filter(|(_, [_, written, _])| *written);
        let writes: BTreeSet<u32> = written
            .filter_map(|(source, _)| from.offset(source.as_ref()?))
            .collect();
        Kernel {
            name: name.to_owned(),
            writes: writes.into_iter().collect(),
            reads_back: uses.values().filter(|used| **used == [true; 3]).count(),
        }
    }

    /// Whether the value `id` is an address.
    fn is_address(&self, id: u32) -> bool {
        let made = self.made.get(&id).map(|&at| &self.instructions[at]);
        made.is_some_and(|made| self.addresses.contains(&made.operands[0]))
    }

    /// The members that `indices`, IDs of an access chain's, take.
    fn members(&self, indices: &[u32]) -> impl Iterator<Item = u32> {
        let constant = |index| self.constants.get(index).copied().unwrap_or(ANY);
        indices.iter().map(constant)
    }
}

/// Where the values of one kernel come from.
struct Sources<'m, 'w> {
    module: &'m Module<'w>,
    reached: Vec<&'m Instruction<'w>>,
    /// What each function's parameters are given, by their IDs.
    given: HashMap<u32, Vec<u32>>,
    /// What each function answers.
    answers: HashMap<u32, Vec<u32>>,
    /// What's put in each variable: the members it's put at, and the value.
    kept: HashMap<u32, Vec<(Members, u32)>>,
    /// The push constants' struct and variable.
    pushed: Option<(u32, u32)>,
}

impl<'m, 'w> Sources<'m, 'w> {
    fn new(module: &'m Module<'w>, entry: u32) -> Self {
        let variables = module.instructions.iter();
        let mut variables = variables.filter(|made| made.opcode == VARIABLE);
        let pushed = variables.find(|made| made.operands[2] == PUSH_CONSTANT);
        let mut sources = Self {
            module,
            reached: module.reached(entry),
            given: HashMap::new(),
            answers: HashMap::new(),
            kept: HashMap::new(),
            pushed: pushed.map(|made| (module.pointees[&made.operands[0]], made.operands[1])),
        };
        let mut function = 0;
        for instruction in &sources.reached {
            match (instruction.opcode, instruction.operands) {
                (FUNCTION, &[_, id, ..]) => function = id,
                (CALL, &[_, _, called, ref given @ ..]) => {
                    let body = &module.instructions[module.functions[&called].clone()];
                    let parameters = body.iter().filter(|made| made.opcode == PARAMETER);
                    for (parameter, &given) in parameters.zip(given) {
                        let all = sources.given.entry(parameter.operands[1]).or_default();
                        all.push(given);
                    }
                }
                (RETURN_VALUE, &[value]) => {
                    sources.answers.entry(function).or_default().push(value);
                }
                _ => {}
            }
        }
        let mut kept: HashMap<u32, Vec<(Members, u32)>> = HashMap::new();
        for instruction in &sources.reached {
            let put = match (instruction.opcode, instruction.operands) {
                (STORE, &[pointer, value, ..]) => (pointer, value),
                (VARIABLE, &[_, id, _, value]) => (id, value),
                _ => continue,
            };
            if !module.is_address(put.0) {
                for (variable, members) in sources.variables(put.0) {
                    kept.entry(variable).or_default().push((members, put.1));
                }
            }
        }
        sources.kept = kept;
        sources
    }

    /// The variables that `pointer`, no address, may point into, and the members it points at.
    fn variables(&self, pointer: u32) -> Vec<(u32, Members)> {
        let mut found = Vec::new();
        let mut next = vec![(pointer, Members::new())];
        while let Some((pointer, members)) = next.pop() {
            let Some(&at) = self.module.made.get(&pointer) else {
                continue;
            };
            let Instruction { opcode, operands } = self.module.instructions[at];
            match opcode {
                VARIABLE => found.push((pointer, members)),
                65..=67 | 70 => {
                    let indices = &operands[if opcode < 67 { 3 } else { 4 }..];
                    let all = self.module.members(indices).chain(members).collect();
                    next.push((operands[2], all));
                }
                PARAMETER => {
                    let given = self.given.get(&pointer).into_iter().flatten();
                    next.extend(given.map(|&given| (given, members.clone())));
                }
                _ => {}
            }
        }
        found
    }

    /// Where the address `id` may come from, by the members taken from the push constants to it, or
    /// `None` for what can't be followed. `deep` addresses were followed on the way.
    fn address(&self, id: u32, deep: usize) -> BTreeSet<Option<Members>> {
        let mut found = BTreeSet::new();
        if deep > DEEPEST {
            return BTreeSet::from([None]);
        }
        let mut seen = HashSet::new();
        // Values, and the members of each that the address is.
        let mut next = vec![(id, Members::new())];
        while let Some((id, members)) = next.pop() {
            if !seen.insert((id, members.clone())) {
                continue;
            }
            let Some(&at) = self.module.made.get(&id) else {
                found.insert(None);
                continue;
            };
            let Instruction { opcode, operands } = self.module.instructions[at];
            match opcode {
                // What's undefined, constant or null is no address.
                1 | CONSTANT..=46 => {}
                LOAD if self.module.is_address(operands[2]) => {
                    // The address of what holds it, and where in that it is.
                    let (base, within) = self.within(operands[2]);
                    for source in self.address(base, deep + 1) {
                        found.insert(source.map(|mut source| {
                            source.push(AT);
                            source.extend(within.iter().chain(&members));
                            source
                        }));
                    }
                }
                LOAD => {
                    let variables = self.variables(operands[2]);
                    if variables.is_empty() {
                        found.insert(None);
                    }
                    for (variable, mut at) in variables {
                        at.extend(&members);
                        if self.pushed.is_some_and(|(_, pushed)| pushed == variable) {
                            found.insert(Some(at));
                            continue;
                        }
                        for (put, value) in self.kept.get(&variable).into_iter().flatten() {
                            let same = |(a, b): (&u32, &u32)| a == b || [*a, *b].contains(&ANY);
                            if put.iter().zip(&at).all(same) {
                                let rest = at.get(put.len()..).unwrap_or_default();
                                next.push((*value, rest.to_vec()));
                            }
                        }
                    }
                }
                65..=67 | 70 => next.push((self.within(id).0, Members::new())),
                COMPOSITE_EXTRACT => {
                    let all = operands[3..].iter().copied().chain(members).collect();
                    next.push((operands[2], all));
                }
                COMPOSITE_CONSTRUCT => {
                    let parts = &operands[2..];
                    match members.split_first() {
                        Some((&member, rest)) if (member as usize) < parts.len() => {
                            next.push((parts[member as usize], rest.to_vec()));
                        }
                        _ => next.extend(parts.iter().map(|&part| (part, Members::new()))),
                    }
                }
                CALL => {
                    let answers = self.answers.get(&operands[2]).into_iter().flatten();
                    next.extend(answers.map(|&answer| (answer, members.clone())));
                }
                PARAMETER => {
                    let given = self.given.get(&id).into_iter().flatten();
                    next.extend(given.map(|&given| (given, members.clone())));
                }
                PHI => next.extend(
                    operands[2..]
                        .iter()
                        .step_by(2)
                        .map(|&id| (id, members.clone())),
                ),
                SELECT => next.extend(operands[3..5].iter().map(|&id| (id, members.clone()))),
                // A copy, or the same bits by another type.
                83 | 400 => next.push((operands[2], members)),
                113 | 117 | 120 | 124 => next.push((operands[2], Members::new())),
                // Sums, and words put together.
                79 | 82 | 128 | 130 | 196 | 197 => {
                    let parts = &operands[2..if opcode == 82 {
                        4
                    } else {
                        operands.len().min(4)
                    }];
                    next.extend(parts.iter().map(|&part| (part, Members::new())));
                }
                _ => {
                    found.insert(None);
                }
            }
        }
        found
    }

    /// The address that `pointer` is reached from, and the members taken from there.
    fn within(&self, pointer: u32) -> (u32, Members) {
        let (mut pointer, mut members) = (pointer, Members::new());
        while let Some(&at) = self.module.made.get(&pointer)
            && let Instruction { opcode, operands } = self.module.instructions[at]
            && matches!(opcode, 65..=67 | 70)
        {
            let indices = &operands[if opcode < 67 { 3 } else { 4 }..];
            members = self.module.members(indices).chain(members).collect();
            pointer = operands[2];
        }
        (pointer, members)
    }

    /// The byte offset among the push constants of the address `source`, if it's one of theirs.
    fn offset(&self, source: &Members) -> Option<u32> {
        let &[member] = source.as_slice() else {
            return None;
        };
        self.module.offsets.get(&(self.pushed?.0, member)).copied()
    }
}
