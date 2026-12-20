//! Compiles a parsed file into a [`Template`] and a [`Sheet`], checking every node on the way.

mod props;
mod reads;

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::mem;
use std::sync::Arc;

use props::Draft;
pub(crate) use props::behaves;
use reads::{image, literal, whole_span};

use super::{BoundSet, Compiled, Const, Expr, ExprId, Holds, Step, Template, TemplateNode, Type};
use crate::ast::{self, Assign, Component, For, If, Item, What, Word};
use crate::codes;
use crate::diag::{Diags, Span, Text, brief, suggest};
use crate::elsewhere;
use crate::host::AssetKind;
use crate::library::Linked;
use crate::node::{self, Kind, States, hash, mix};
#[cfg(doc)]
use crate::style::Sheet;
use crate::style::{self, Builder, StyleId};
use crate::syntax::capital;
use crate::value::{Flat, Lit, Prop, Refusal};

/// A file's most nodes, once its components are in place. Instances, `for`s and `if`s count.
pub(crate) const MOST_NODES: usize = 10_000;

/// The most names, texts and places for data that a file's nodes have between them.
const MOST_READS: usize = 200_000;

/// The most expanded expression nodes in a single expression, guarding against DAG blow-ups.
const MOST_EXPR_COST: usize = 4096;

/// How deep nodes nest once components are in place. Instances, `for`s and `if`s count.
const MOST_DEPTH: u32 = 96;

/// The most parameters a component takes.
const MOST_PARAMS: usize = 64;

/// The most styles a file has.
const MOST_STYLES: usize = 2048;

/// Compiles the first of `linked`'s files. What's wrong with it goes in `diags`, and what comes
/// back is then good for nothing.
pub(crate) fn compile(linked: &Linked<'_>, diags: &mut Diags) -> Compiled {
    let file = linked.files[0];
    cycles(linked, diags);
    let flags = flags(linked, diags);
    let mut weaver = Weaver {
        linked,
        styles: Builder::new(linked, flags),
        out: Template::default(),
        names: HashMap::new(),
        conds: vec![Cond::default()],
        wanted: Vec::new(),
        stack: Vec::new(),
        count: 0,
        expr_cost: Vec::new(),
        expanded_reads: 0,
        full: false,
        trial: false,
        vague: HashSet::new(),
        homes: HashMap::new(),
    };
    if let Some(past) = file.styles.get(MOST_STYLES) {
        let message = format!("a file holds at most {MOST_STYLES} styles");
        diags.add(&file.source, past.name.span, codes::UI_TOO_BIG, message);
    } else {
        for at in 0..file.styles.len() {
            if diags.full() {
                break;
            }
            weaver.styles.make((0, at), diags);
        }
    }
    weaver.slots(diags);
    weaver.root(diags);
    let template = mem::take(&mut weaver.out);
    for component in &file.components {
        if !diags.full() {
            weaver.try_component(component, diags);
        }
    }
    Compiled {
        template,
        sheet: weaver.styles.finish(),
    }
}

/// The components that `items` name outright, and where, through their highlights too.
fn uses<'a>(items: &'a [Item], visit: &mut dyn FnMut(&'a str, Span)) {
    for item in items {
        match item {
            Item::Node(node) => {
                if capital(&node.kind.text) {
                    visit(&node.kind.text, node.kind.span);
                }
                if let Some((name, span)) = highlight(node) {
                    visit(name, span);
                }
                uses(&node.items, visit);
            }
            Item::For(each) => uses(&each.items, visit),
            Item::If(branch) => {
                uses(&branch.then, visit);
                uses(&branch.other, visit);
            }
            Item::Slot(_) => {}
        }
    }
}

/// The component `node`'s highlight names, and where.
fn highlight(node: &ast::Node) -> Option<(&str, Span)> {
    let assign = node
        .props
        .iter()
        .find(|prop| &*prop.name.text == "highlight")?;
    match assign.value.first() {
        Some(ast::Part {
            what: What::Word(name),
            span,
        }) => Some((name, *span)),
        _ => None,
    }
}

/// Refuses components of the file that reach themselves.
///
/// Files don't use each other in circles, so such components are all in one.
fn cycles(linked: &Linked<'_>, diags: &mut Diags) {
    let file = linked.files[0];
    let reach: Vec<Vec<(usize, Span)>> = (file.components.iter())
        .map(|component| {
            let mut reached = Vec::new();
            uses(&component.items, &mut |name, span| {
                if let Some(&(0, at)) = linked.scopes[0].components.get(name) {
                    reached.push((at, span));
                }
            });
            reached
        })
        .collect();
    // 0 for one not seen, 1 for one that leads to the one looked at, 2 for one that's done.
    let mut seen = vec![0_u8; reach.len()];
    for start in 0..reach.len() {
        if seen[start] != 0 {
            continue;
        }
        seen[start] = 1;
        let mut path = vec![(start, 0)];
        while let Some((at, next)) = path.last_mut() {
            let Some(&(to, span)) = reach[*at].get(*next) else {
                seen[*at] = 2;
                path.pop();
                continue;
            };
            *next += 1;
            let name = &file.components[to].name.text;
            match seen[to] {
                0 => {
                    seen[to] = 1;
                    path.push((to, 0));
                }
                1 => {
                    let message = format!("component `{name}` holds itself through this `{name}`");
                    diags.add(&file.source, span, codes::UI_CYCLE, message);
                }
                _ => {}
            }
        }
    }
}

/// The flags that the file's nodes have, and those of the components it uses.
fn flags(linked: &Linked<'_>, diags: &mut Diags) -> Vec<Arc<str>> {
    let file = linked.files[0];
    let mut found: Vec<Arc<str>> = Vec::new();
    let mut seen = HashSet::new();
    let mut todo: VecDeque<(usize, &[Item])> = VecDeque::from([(0, file.items.as_slice())]);
    for (at, component) in file.components.iter().enumerate() {
        seen.insert((0, at));
        todo.push_back((0, &component.items));
    }
    while let Some((at, items)) = todo.pop_front() {
        let (source, scope) = (&linked.files[at].source, &linked.scopes[at]);
        for item in items {
            match item {
                Item::Node(node) => {
                    for flag in &node.flags {
                        let name = &flag.name.text;
                        let blocks = ["enter", "leave", "loop", "pulse", "part"];
                        if States::named(name).is_some() || blocks.contains(&&**name) {
                            let message = format!(
                                "`{name}` means something in every style already: name the flag \
                                 otherwise"
                            );
                            diags.add(source, flag.name.span, codes::UI_BAD_NAME, message);
                        } else if !found.contains(name) {
                            if found.len() == States::FLAGS {
                                let message = format!(
                                    "a file's nodes have at most {} flags between them, its \
                                     components' counted: {} are in use",
                                    States::FLAGS,
                                    found.join(", ")
                                );
                                diags.add(source, flag.name.span, codes::UI_TOO_BIG, message);
                                return found;
                            }
                            found.push(name.clone());
                        }
                    }
                    todo.push_back((at, &node.items));
                }
                Item::For(each) => todo.push_back((at, &each.items)),
                Item::If(branch) => {
                    todo.push_back((at, &branch.then));
                    todo.push_back((at, &branch.other));
                }
                Item::Slot(_) => {}
            }
        }
        uses(items, &mut |name, _| {
            if let Some(&(file, component)) = scope.components.get(name)
                && seen.insert((file, component))
            {
                todo.push_back((file, &linked.files[file].components[component].items));
            }
        });
    }
    found
}

/// A choice of a branch, under the one above it. The first is the file itself.
#[derive(Clone, Copy, Debug, Default)]
struct Cond {
    above: u32,
    depth: u32,
}

/// Where a name is taken.
struct Named {
    cond: u32,
    /// The list whose items it's made for, as [`Spot::list`] has it.
    list: Option<u64>,
    file: usize,
    span: Span,
}

/// What a name stands for where it's read.
#[derive(Clone, Copy)]
struct Given {
    expr: ExprId,
    ty: Type,
    /// Where an argument is written: what's wrong with its type is its fault, not the component's.
    blame: Option<(usize, Span)>,
}

/// A component's arguments, by its parameters' names.
type Args<'a> = HashMap<&'a str, Given>;

/// What names mean where nodes are written.
#[derive(Clone, Copy)]
struct Env<'e, 'a> {
    /// The file whose styles and components are in scope.
    file: usize,
    /// The component the nodes are written in, and its arguments. Without one, names are data's.
    component: Option<(&'a Component, &'e Args<'a>)>,
    /// The item of the `for` around, and its list, `None` for a parameter's.
    item: Option<(&'a str, Option<u16>)>,
    /// What goes before the names written here, for the nodes of a named instance.
    prefix: Option<&'e Arc<str>>,
    /// What the instance's braces hold, and what names mean there.
    slot: Option<(&'a [Item], &'e Self)>,
    /// How many components are open where it's written.
    open: usize,
    /// The instance that the nodes are from: its file and place.
    instance: Option<(usize, Span)>,
}

/// Where nodes go.
#[derive(Clone)]
struct Spot {
    along: Along,
    /// Set inside a `for`: a number that tells its list from others.
    list: Option<u64>,
    /// What its children's marks start from: the instance they're in.
    seed: u64,
    cond: u32,
    depth: u32,
    top: Top,
    highlight: bool,
    /// The outermost instance around, its file and place.
    site: Option<(usize, Span)>,
}

/// The way a parent lays its children, which a spacer fills.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Along {
    Across,
    Down,
    Both,
}

/// Whether a node is the top of a component.
#[derive(Clone)]
enum Top {
    No,
    /// Of an instance without a name.
    Unnamed,
    /// Of an instance whose name it takes.
    Named(Arc<str>),
}

/// The unnamed children a parent has so far, by what they are.
type Kin = HashMap<u64, u32>;

/// Walks a file's nodes into a template, checking each.
struct Weaver<'a> {
    linked: &'a Linked<'a>,
    styles: Builder<'a>,
    out: Template,
    names: HashMap<Arc<str>, Vec<Named>>,
    conds: Vec<Cond>,
    /// The names that `focus` and `first` want, and where.
    wanted: Vec<(Arc<str>, usize, Span)>,
    /// The components open around what's walked.
    stack: Vec<(usize, usize)>,
    count: usize,
    /// Expanded node count for each expression in `out.exprs`.
    expr_cost: Vec<usize>,
    /// Cumulative expanded expression reads across the file.
    expanded_reads: usize,
    /// Set once the file is refused for its size, so the walk ends.
    full: bool,
    /// Set while a component is checked by itself. What it uses isn't walked into then, so checking
    /// every component takes time with the file's length.
    trial: bool,
    /// The slots whose defaults couldn't be read, so their types aren't known.
    vague: HashSet<u16>,
    /// The file that each value given to a parameter is written in. A style it names is looked for
    /// there, however many components pass it on.
    homes: HashMap<ExprId, usize>,
}

impl<'a> Weaver<'a> {
    fn source(&self, file: usize) -> &'a Text {
        &self.linked.files[file].source
    }

    fn push(&mut self, expr: Expr) -> ExprId {
        let cost = self.expr_cost_of(&expr);
        self.expr_cost.push(cost);
        self.expanded_reads = self.expanded_reads.saturating_add(cost);
        self.out.exprs.push(expr);
        ExprId(self.out.exprs.len() as u32 - 1)
    }

    fn expr_cost_of(&self, expr: &Expr) -> usize {
        let of = |id: ExprId| self.expr_cost.get(id.0 as usize).copied().unwrap_or(1);
        match expr {
            Expr::Const(_)
            | Expr::Slot(_)
            | Expr::Field { .. }
            | Expr::Key { .. }
            | Expr::Count(_) => 1,
            Expr::Not(inner) => 1_usize.saturating_add(of(*inner)),
            Expr::Test(_, a, b) => 1_usize.saturating_add(of(*a)).saturating_add(of(*b)),
            Expr::Said(pieces) => {
                let mut sum = 1_usize;
                for &(piece, _) in self.out.pieces(pieces) {
                    sum = sum.saturating_add(of(piece));
                }
                sum
            }
        }
    }

    pub(super) fn note_read(&mut self, expr: ExprId) {
        let cost = self.expr_cost.get(expr.0 as usize).copied().unwrap_or(1);
        self.expanded_reads = self.expanded_reads.saturating_add(cost);
    }

    /// Checks that `expr` and cumulative expanded reads stay within compile limits.
    ///
    /// Reports `ui.too_many_nodes` once and stops the walk if either limit is exceeded.
    pub(super) fn check_expr(
        &mut self,
        expr: ExprId,
        span: Span,
        env: &Env<'_, 'a>,
        diags: &mut Diags,
    ) -> bool {
        if self.full {
            return false;
        }
        let cost = self.expr_cost.get(expr.0 as usize).copied().unwrap_or(1);
        if cost <= MOST_EXPR_COST && self.reads() <= MOST_READS {
            return true;
        }
        let (file, span) = env.instance.unwrap_or((env.file, span));
        let message = format!(
            "a file makes at most {MOST_NODES} nodes, its components' counted, and they read at \
             most {MOST_READS} values: a `for` over a list makes any number"
        );
        diags.add(self.source(file), span, codes::UI_TOO_MANY_NODES, message);
        self.full = true;
        false
    }

    fn constant(&mut self, value: Const) -> ExprId {
        self.push(Expr::Const(value))
    }

    fn reads(&self) -> usize {
        let out = &self.out;
        self.expanded_reads
            .saturating_add(out.said.len())
            .saturating_add(out.bound.len())
            .saturating_add(out.holes.len())
            .saturating_add(out.options.len())
    }

    /// Walks the file's own nodes, then checks what it says of itself.
    fn root(&mut self, diags: &mut Diags) {
        let file = self.linked.files[0];
        let env = Env {
            file: 0,
            component: None,
            item: None,
            prefix: None,
            slot: None,
            open: 0,
            instance: None,
        };
        let mut seen = HashMap::new();
        for assign in &file.props {
            if diags.full() {
                break;
            }
            let name = &assign.name;
            if let Some(first) = seen.insert(&*name.text, name.span) {
                style::written_twice(&name.text, name.span, first, &file.source, diags);
                continue;
            }
            match &*name.text {
                "focus" => {
                    if let Some(node) = self.word(assign, "a node's name", &env, diags) {
                        self.wanted.push((node.clone(), 0, assign.place()));
                        self.out.focus = Some(node);
                    }
                }
                "wasd" => {
                    self.out.wasd = self.literal_flag(assign, &env, diags).unwrap_or_default();
                }
                "prompts" => {
                    self.out.no_prompts = self
                        .choice(assign, "`none`", &[("none", true)], &env, diags)
                        .unwrap_or_default();
                }
                _ => {
                    let message = format!(
                        "a file itself takes only `focus`, `wasd` and `prompts`: `{}` goes in a \
                         node's braces",
                        brief(&name.text)
                    );
                    diags.add(&file.source, name.span, codes::UI_BAD_PROPERTY, message);
                }
            }
        }
        let spot = Spot::top();
        self.items(&file.items, &env, &spot, &mut Kin::new(), diags);
        self.find_wanted(diags);
    }

    /// Checks `component` by itself, so one that nothing here uses is checked too.
    fn try_component(&mut self, component: &'a Component, diags: &mut Diags) {
        self.out = Template::default();
        self.names.clear();
        self.conds.truncate(1);
        self.wanted.clear();
        self.stack.clear();
        self.homes.clear();
        self.expr_cost.clear();
        self.expanded_reads = 0;
        (self.count, self.full, self.trial) = (0, false, true);
        // What `Given::any` stands for.
        self.constant(Const::Number(0.0));
        let source = self.source(0);
        if let Some(past) = component.params.get(MOST_PARAMS) {
            let message = format!("a component takes at most {MOST_PARAMS} parameters");
            diags.add(source, past.name.span, codes::UI_TOO_BIG, message);
            return;
        }
        let mut args = Args::new();
        for param in &component.params {
            let name = &param.name;
            let mut given = Given {
                expr: ExprId(0),
                ty: Type::Any,
                blame: None,
            };
            let mut value = Const::Number(0.0);
            if !param.default.is_empty()
                && let Some(default) = self.default(&param.default, source, "a default", diags)
            {
                (given.ty, value) = (default.ty(), default);
            }
            given.expr = self.constant(value);
            if given.ty != Type::Any {
                self.homes.insert(given.expr, 0);
            }
            if args.insert(&name.text, given).is_some() {
                let called = &component.name.text;
                let message = format!("`{called}` has two parameters `{}`", name.text);
                diags.add(source, name.span, codes::UI_DUPLICATE_NAME, message);
            }
        }
        let env = Env {
            file: 0,
            component: Some((component, &args)),
            item: None,
            prefix: None,
            slot: None,
            open: 0,
            instance: None,
        };
        let spot = Spot {
            top: Top::Unnamed,
            ..Spot::top()
        };
        self.items(&component.items, &env, &spot, &mut Kin::new(), diags);
        self.find_wanted(diags);
    }

    fn items(
        &mut self,
        items: &'a [Item],
        env: &Env<'_, 'a>,
        spot: &Spot,
        kin: &mut Kin,
        diags: &mut Diags,
    ) {
        for item in items {
            if self.full || diags.full() {
                return;
            }
            let span = item.span();
            let (file, span) = spot.site.unwrap_or((env.file, span));
            self.count += 1;
            if self.count > MOST_NODES || self.reads() > MOST_READS {
                let message = format!(
                    "a file makes at most {MOST_NODES} nodes, its components' counted, and they \
                     read at most {MOST_READS} values: a `for` over a list makes any number"
                );
                diags.add(self.source(file), span, codes::UI_TOO_MANY_NODES, message);
                self.full = true;
                return;
            }
            if spot.depth == MOST_DEPTH {
                let message = format!(
                    "nodes nest {MOST_DEPTH} deep at most, their components and branches counted"
                );
                diags.add(self.source(file), span, codes::UI_TOO_BIG, message);
                return;
            }
            match item {
                Item::Node(node) if capital(&node.kind.text) => {
                    self.instance(node, env, spot, kin, diags);
                }
                Item::Node(node) => self.node(node, env, spot, kin, diags),
                Item::For(each) => self.each(each, env, spot, kin, diags),
                Item::If(branch) => self.branch(branch, env, spot, kin, diags),
                Item::Slot(span) => self.slot(*span, env, spot, kin, diags),
            }
        }
    }

    fn slot(
        &mut self,
        span: Span,
        env: &Env<'_, 'a>,
        spot: &Spot,
        kin: &mut Kin,
        diags: &mut Diags,
    ) {
        if env.component.is_none() {
            let message = "a `slot` goes in a component: it's where its instances' children go";
            diags.add(self.source(env.file), span, codes::UI_SYNTAX, message);
        }
        let Some((items, outer)) = env.slot else {
            return;
        };
        let spot = Spot {
            top: Top::No,
            depth: spot.depth + 1,
            ..spot.clone()
        };
        // The children are the user's, so the components around the slot aren't around them.
        let inner = self.stack.split_off(outer.open.min(self.stack.len()));
        self.items(items, outer, &spot, kin, diags);
        self.stack.extend(inner);
    }

    fn each(
        &mut self,
        each: &'a For,
        env: &Env<'_, 'a>,
        spot: &Spot,
        kin: &mut Kin,
        diags: &mut Diags,
    ) {
        let source = self.source(env.file);
        if spot.list.is_some() {
            let message = "a `for` can't go in another, not through a component either: flatten \
                           the two lists into one";
            diags.add(source, each.span, codes::UI_SYNTAX, message);
            return;
        }
        let Some(given) = self.name(&each.list.text, each.list.span, env, diags) else {
            return;
        };
        let list = match given.ty {
            Type::List(list) => Some(list),
            Type::Any => None,
            ty => {
                let (file, span) = given.blame.unwrap_or((env.file, each.list.span));
                let message = format!(
                    "a `for` goes through a list, and `{}` is {}",
                    each.list.text,
                    ty.called()
                );
                diags.add(self.source(file), span, codes::UI_WRONG_TYPE, message);
                return;
            }
        };
        let at = self.out.steps.len();
        self.out.steps.push(Step::For {
            list: list.unwrap_or_default(),
            end: 0,
        });
        let env = Env {
            item: Some((&each.item.text, list)),
            ..*env
        };
        let spot = Spot {
            list: Some(list.map_or_else(|| hash(&each.list.text), u64::from)),
            depth: spot.depth + 1,
            top: Top::No,
            ..spot.clone()
        };
        self.items(&each.items, &env, &spot, kin, diags);
        let past = self.out.steps.len() as u32;
        if let Step::For { end, .. } = &mut self.out.steps[at] {
            *end = past;
        }
    }

    fn branch(
        &mut self,
        branch: &'a If,
        env: &Env<'_, 'a>,
        spot: &Spot,
        kin: &mut Kin,
        diags: &mut Diags,
    ) {
        let test = self.reading(&branch.test, env, diags);
        let (expr, ty) = match test {
            Some(Lit::Read { expr, ty, .. }) => (expr, ty),
            // Walked all the same, for what else is wrong.
            _ => (ExprId(0), Type::Any),
        };
        if !ty.fits(Type::Flag) {
            let given = brief(self.source(env.file).slice(branch.test.span));
            let refusal = Refusal {
                span: branch.test.span,
                code: codes::UI_WRONG_TYPE,
                message: format!(
                    "an `if` takes a flag or a test, and `{given}` is {}: write one, such as `if \
                     {given}{} {{`",
                    ty.called(),
                    match ty {
                        Type::Number => " > 0",
                        Type::List(_) => ".count > 0",
                        _ => " == \"…\"",
                    }
                ),
            };
            self.refuse(refusal, &[], env, diags);
        }
        let at = self.out.steps.len();
        self.out.steps.push(Step::If {
            test: expr,
            other: 0,
            end: 0,
        });
        let mut middle = 0;
        for (which, items) in [&branch.then, &branch.other].into_iter().enumerate() {
            if which == 1 {
                middle = self.out.steps.len() as u32;
            }
            self.conds.push(Cond {
                above: spot.cond,
                depth: self.conds[spot.cond as usize].depth + 1,
            });
            let spot = Spot {
                cond: self.conds.len() as u32 - 1,
                depth: spot.depth + 1,
                ..spot.clone()
            };
            self.items(items, env, &spot, kin, diags);
        }
        let past = self.out.steps.len() as u32;
        if let Step::If { other, end, .. } = &mut self.out.steps[at] {
            (*other, *end) = (middle, past);
        }
    }

    /// The arguments that an instance of component `at` gets: what `node` gives it, and its
    /// defaults for the rest. `None`, reported, if it can't be made.
    fn args(
        &mut self,
        at: (usize, usize),
        called: &Word,
        node: Option<&'a ast::Node>,
        env: &Env<'_, 'a>,
        diags: &mut Diags,
    ) -> Option<Args<'a>> {
        let source = self.source(env.file);
        let component = &self.linked.files[at.0].components[at.1];
        let name = &component.name.text;
        if component.params.len() > MOST_PARAMS {
            return None;
        }
        let mut args = Args::new();
        let mut whole = true;
        let mut seen = HashMap::new();
        for assign in node.into_iter().flat_map(|node| &node.props) {
            if self.full || diags.full() {
                break;
            }
            let word = &assign.name;
            if let Some(first) = seen.insert(&*word.text, word.span) {
                style::written_twice(&word.text, word.span, first, source, diags);
                continue;
            }
            let param = component
                .params
                .iter()
                .find(|param| param.name.text == word.text);
            let Some(param) = param else {
                let names = component.params.iter().map(|param| &*param.name.text);
                let near = suggest(&word.text, names.clone());
                let names = names.map(|name| format!("`{name}`")).collect::<Vec<_>>();
                let takes = match names.is_empty() {
                    true => "it takes nothing".to_owned(),
                    false => format!("it takes {}", names.join(", ")),
                };
                let property = Prop::named(&word.text).is_some() || behaves(&word.text);
                let message = match (&*near, property) {
                    ("", true) if &*word.text == "show" => format!(
                        "`{name}` is a component, so it takes only its parameters: put it in an \
                         `if … {{ }}`, or in a `stack` that has the `show`"
                    ),
                    ("", true) => format!(
                        "`{name}` is a component, so it takes only its parameters: put it in a \
                         `stack` that has the `{}`",
                        word.text
                    ),
                    ("", false) => {
                        format!("`{name}` has no parameter `{}`: {takes}", brief(&word.text))
                    }
                    _ => format!("`{name}` has no parameter `{}`{near}", brief(&word.text)),
                };
                diags.add(source, word.span, codes::UI_BAD_PARAM, message);
                continue;
            };
            let Some(given) = self.argument(assign, env, diags) else {
                // Given, though wrongly: not missing.
                whole = false;
                args.insert(&param.name.text, Given::any());
                continue;
            };
            args.insert(&param.name.text, given);
        }
        for item in node.into_iter().flat_map(|node| &node.spreads) {
            if diags.full() {
                break;
            }
            let Some((_, list)) = env.item.filter(|(known, _)| **known == *item.text) else {
                let message = format!(
                    "`..{0}` passes a `for`'s item, and `{0}` isn't one here",
                    item.text
                );
                diags.add(source, item.span, codes::UI_NO_DATA, message);
                whole = false;
                continue;
            };
            for param in &component.params {
                let field = &param.name.text;
                if args.contains_key(&**field) {
                    continue;
                }
                let Some(list) = list else {
                    args.insert(field, Given::any());
                    continue;
                };
                let Holds::List(shape) = &self.out.slots[list as usize].holds else {
                    continue;
                };
                let found = shape.fields.iter().position(|(known, _)| known == field);
                let (expr, ty) = match found {
                    Some(at) => {
                        let field = at as u16;
                        let ty = shape.fields[at].1.ty();
                        (Expr::Field { list, field }, ty)
                    }
                    None if &**field == "key" && shape.numbered => {
                        (Expr::Key { list }, Type::Number)
                    }
                    None if &**field == "key" => (Expr::Key { list }, Type::Text),
                    None => continue,
                };
                let given = Given {
                    expr: self.push(expr),
                    ty,
                    blame: Some((env.file, item.span)),
                };
                args.insert(field, given);
            }
        }
        let mut missing = Vec::new();
        for param in &component.params {
            let field = &param.name.text;
            let default = match param.default.is_empty() {
                true => None,
                false => {
                    let home = self.source(at.0);
                    let default = self.default(&param.default, home, "a default", diags);
                    whole &= default.is_some();
                    default
                }
            };
            match (args.get(&**field), default) {
                (Some(given), Some(default)) if !given.ty.fits(default.ty()) => {
                    let (file, span) = given.blame.unwrap_or((env.file, called.span));
                    let text = match default.ty() {
                        Type::Text => ". A string makes it text: `\"{gold}\"`",
                        _ => "",
                    };
                    let message = format!(
                        "`{field}` of `{name}` is {}, as its default says, and this is {}{text}",
                        default.ty().called(),
                        given.ty.called()
                    );
                    diags.add(self.source(file), span, codes::UI_WRONG_TYPE, message);
                    whole = false;
                }
                (Some(_), _) => {}
                (None, Some(default)) => {
                    let ty = default.ty();
                    let expr = self.constant(default);
                    self.homes.insert(expr, at.0);
                    let given = Given {
                        expr,
                        ty,
                        blame: None,
                    };
                    args.insert(field, given);
                }
                (None, None) if param.default.is_empty() => missing.push(format!("`{field}`")),
                (None, None) => {}
            }
        }
        if self.full {
            return None;
        }
        if !missing.is_empty() {
            let message = format!(
                "`{name}` needs {}, which {} no default",
                missing.join(", "),
                if missing.len() == 1 { "has" } else { "have" }
            );
            diags.add(source, called.span, codes::UI_BAD_PARAM, message);
            whole = false;
        }
        whole.then_some(args)
    }

    /// The value that `assign` gives a parameter.
    fn argument(&mut self, assign: &Assign, env: &Env<'_, 'a>, diags: &mut Diags) -> Option<Given> {
        let flat = self.flat(&assign.value, env, diags)?;
        let span = whole_span(&flat);
        let blame = Some((env.file, span));
        let value = match flat.as_slice() {
            [
                Flat {
                    lit: Lit::Read { expr, ty, alpha },
                    ..
                },
            ] if *alpha == 1.0 => {
                let (expr, ty) = (*expr, *ty);
                return Some(Given { expr, ty, blame });
            }
            [flat] => literal(&flat.lit),
            _ => image(&flat),
        };
        let Some(value) = value else {
            let source = self.source(env.file);
            let message = format!(
                "a parameter takes one value: a number, `true` or `false`, text, a color, an image \
                 or a binding, not `{}`",
                brief(source.slice(span))
            );
            diags.add(source, span, codes::UI_BAD_VALUE, message);
            return None;
        };
        if let Const::Image(name) = &value {
            self.styles.names.id(AssetKind::Image, name);
        }
        let ty = value.ty();
        let expr = self.constant(value);
        self.homes.insert(expr, env.file);
        Some(Given { expr, ty, blame })
    }

    fn component(
        &mut self,
        name: &Word,
        env: &Env<'_, 'a>,
        diags: &mut Diags,
    ) -> Option<(usize, usize)> {
        let found = self.linked.scopes[env.file].components.get(&*name.text);
        if found.is_none() {
            let lower = name.text.to_ascii_lowercase();
            let message = match Kind::named(&lower) {
                Some(_) => format!("kinds are in lower case: `{lower}`"),
                None => {
                    let names = self.linked.scopes[env.file].components.keys().copied();
                    let mut names: Vec<_> = names.collect();
                    names.sort_unstable();
                    let near = suggest(&name.text, names);
                    format!("no component is named `{}`{near}", brief(&name.text))
                }
            };
            let source = self.source(env.file);
            diags.add(source, name.span, codes::UI_NO_COMPONENT, message);
        }
        found.copied()
    }

    fn instance(
        &mut self,
        node: &'a ast::Node,
        env: &Env<'_, 'a>,
        spot: &Spot,
        kin: &mut Kin,
        diags: &mut Diags,
    ) {
        let source = self.source(env.file);
        let at = self.component(&node.kind, env, diags);
        let args = at.and_then(|at| self.args(at, &node.kind, Some(node), env, diags));
        if let Some(text) = &node.text {
            let component = at.map(|at| &self.linked.files[at.0].components[at.1]);
            let param = component.and_then(|component| component.params.first());
            let message = match param {
                Some(param) => format!(
                    "a component takes no string: give it to a parameter, such as `{} {{ {}: {} \
                     }}`",
                    node.kind.text,
                    param.name.text,
                    brief(source.slice(text.span))
                ),
                None => "a component takes no string, and this one no parameters".to_owned(),
            };
            diags.add(source, text.span, codes::UI_BAD_PARAM, message);
        }
        let Some(at) = at else {
            // What's in its braces is checked all the same.
            self.items(&node.items, env, &spot.deeper(), &mut Kin::new(), diags);
            return;
        };
        let component = &self.linked.files[at.0].components[at.1];
        let called = &component.name.text;
        let inside = node.items.first().map(Item::span);
        if let Some(inside) = inside
            && !has_slot(&component.items)
        {
            let message = format!(
                "`{called}` has no `slot`, so it holds no nodes: put one in it where they should go"
            );
            diags.add(source, inside, codes::UI_BAD_PARAM, message);
        }
        if self.stack.contains(&at) {
            let message = format!("component `{called}` holds itself through this `{called}`");
            diags.add(source, node.kind.span, codes::UI_CYCLE, message);
            return;
        }
        let name = match (&spot.top, &node.name) {
            (Top::Named(name), _) => Some(name.clone()),
            (_, Some(name)) => self.whole_name(name, env, diags),
            _ => None,
        };
        let (mark, key) = match &name {
            Some(_) => {
                let own = node.name.as_ref().map_or("", |name| &name.text);
                (1, hash(own))
            }
            None => (2, hash(called)),
        };
        let mut seed = mix(mix(spot.seed, mark), key);
        if name.is_none() {
            seed = mix(seed, count_kin(kin, seed));
        }
        if self.trial {
            self.items(&node.items, env, &spot.deeper(), &mut Kin::new(), diags);
            return;
        }
        let Some(args) = args else {
            return;
        };
        let place = (env.file, node.kind.span);
        let inner = Env {
            file: at.0,
            component: Some((component, &args)),
            item: None,
            prefix: name.as_ref().or(env.prefix),
            slot: Some((&node.items, env)),
            open: self.stack.len() + 1,
            // The outermost of those whose top this is: naming that one names the node.
            instance: match spot.top {
                Top::Unnamed => env.instance.or(Some(place)),
                _ => Some(place),
            },
        };
        let spot = Spot {
            seed,
            depth: spot.depth + 1,
            top: match &name {
                Some(name) if one_top(&component.items) => Top::Named(name.clone()),
                Some(_) => Top::No,
                None => Top::Unnamed,
            },
            site: spot.site.or(Some(place)),
            ..spot.clone()
        };
        self.stack.push(at);
        self.items(&component.items, &inner, &spot, kin, diags);
        self.stack.pop();
    }

    /// `name` as code knows it: after the name of the instance it's in.
    fn whole_name(
        &mut self,
        name: &Word,
        env: &Env<'_, 'a>,
        diags: &mut Diags,
    ) -> Option<Arc<str>> {
        let Some(prefix) = env.prefix else {
            return Some(name.text.clone());
        };
        let whole = format!("{prefix}.{}", name.text);
        if whole.len() > 256 {
            let message = "a node's name, after those of the instances around it, is at most 256 \
                           bytes";
            diags.add(
                self.source(env.file),
                name.span,
                codes::UI_BAD_NAME,
                message,
            );
            return None;
        }
        Some(whole.into())
    }

    /// Takes `name` for a node, unless another that can be there at the same time has it.
    fn take(
        &mut self,
        name: &Arc<str>,
        span: Span,
        env: &Env<'_, 'a>,
        spot: &Spot,
        diags: &mut Diags,
    ) {
        let list = spot.list;
        let taken = self.names.get(name).map_or(&[][..], Vec::as_slice);
        // Enough to find what a person wrote, and a bound on what a file can ask for.
        let first = taken
            .iter()
            .take(64)
            .find(|first| first.list == list && self.together(first.cond, spot.cond));
        if let Some(first) = first {
            let (line, _) = first.span.place(&self.source(first.file).text);
            let (message, (file, span)) = match env.instance {
                Some(place) => {
                    let message = format!(
                        "this makes a second node named `{name}`, like line {line} of {}: name the \
                         instances, so each has its own, such as `Stat gold {{ … }}`",
                        self.source(first.file).path
                    );
                    (message, place)
                }
                None => {
                    let message = format!(
                        "a node is named `{name}` on line {line} already, and code finds a node by \
                         its name"
                    );
                    (message, (env.file, span))
                }
            };
            diags.add(self.source(file), span, codes::UI_DUPLICATE_NAME, message);
        }
        self.names.entry(name.clone()).or_default().push(Named {
            cond: spot.cond,
            list,
            file: env.file,
            span,
        });
    }

    /// Whether nodes under branches `a` and `b` are there at once for sure: one is under the other.
    ///
    /// Two `if`s may exclude each other, as `shape == "toggle"` and `shape == "slider"` do.
    fn together(&self, mut a: u32, mut b: u32) -> bool {
        let depth = |cond: u32| self.conds[cond as usize].depth;
        if depth(a) < depth(b) {
            (a, b) = (b, a);
        }
        while depth(a) > depth(b) {
            a = self.conds[a as usize].above;
        }
        a == b
    }

    /// Checks that each node that `focus` and `first` name is there, and takes the focus or holds
    /// a control that does.
    fn find_wanted(&mut self, diags: &mut Diags) {
        if self.wanted.is_empty() {
            return;
        }
        let (mut leads, mut next) = (BTreeSet::new(), usize::MAX);
        for (at, step) in self.out.steps.iter().enumerate().rev() {
            let Step::Node(node) = step else {
                continue;
            };
            if node.kind.is_control() {
                next = at;
            }
            if let Some(name) = node.name.as_deref().filter(|_| next < node.end as usize) {
                leads.insert(name);
            }
        }
        for (wanted, file, span) in mem::take(&mut self.wanted) {
            let (name, key) = match wanted.split_once(':') {
                Some((name, key)) => (name, Some(key)),
                None => (&*wanted, None),
            };
            let message = match self.names.get(name) {
                Some(_) if !leads.contains(name) => format!(
                    "`{name}` is no button or widget and holds none, so it can't have the focus"
                ),
                Some(named) => {
                    let listed = named.iter().any(|named| named.list.is_some());
                    match (listed, key) {
                        (true, Some(_)) | (false, None) => continue,
                        (true, None) => format!(
                            "`{name}` is made for each item of a list: name one by its key, such \
                             as `{name}:1`, or the container they're in, for the first"
                        ),
                        (false, Some(_)) => {
                            format!("`{name}` is made once, so it's named without a key")
                        }
                    }
                }
                None => {
                    let near = suggest(name, leads.iter().copied());
                    format!("no button or widget is named `{}`{near}", brief(name))
                }
            };
            diags.add(self.source(file), span, codes::UI_NO_NODE, message);
        }
    }

    fn node(
        &mut self,
        node: &'a ast::Node,
        env: &Env<'_, 'a>,
        spot: &Spot,
        kin: &mut Kin,
        diags: &mut Diags,
    ) {
        let source = self.source(env.file);
        let word = &*node.kind.text;
        let Some(kind) = Kind::named(word) else {
            let names = Kind::ALL.map(Kind::name);
            let hint = match elsewhere::kind(word) {
                Some(hint) => format!(": {hint}"),
                None => match suggest(word, names) {
                    near if near.is_empty() => format!(": the kinds are {}", names.join(", ")),
                    near => near,
                },
            };
            let message = format!("no kind of node is named `{}`{hint}", brief(word));
            diags.add(source, node.kind.span, codes::UI_NO_KIND, message);
            self.items(&node.items, env, &spot.deeper(), &mut Kin::new(), diags);
            return;
        };
        let name = match (&spot.top, &node.name) {
            (Top::Named(name), _) => Some(name.clone()),
            (_, Some(name)) => self.whole_name(name, env, diags),
            _ => None,
        };
        if spot.highlight && kind.is_control() {
            let message = format!("a highlight takes no input, so it holds no `{word}`");
            diags.add(source, node.kind.span, codes::UI_BAD_VALUE, message);
        } else if let Some(name) = &name
            && !spot.highlight
        {
            let span = node.name.as_ref().map_or(node.kind.span, |name| name.span);
            self.take(name, span, env, spot, diags);
        } else if kind.is_control() {
            self.unnamed(node, env, spot, diags);
        }
        let mark = match &node.name {
            Some(name) => mix(mix(spot.seed, 3), hash(&name.text)),
            None => {
                let mark = mix(mix(spot.seed, 4), kind as u64);
                mix(mark, count_kin(kin, mark))
            }
        };
        let mut draft = Draft::new(node);
        if let Some(text) = &node.text {
            draft.text = self.own_text(kind, node, text, env, diags);
        }
        if kind == Kind::Spacer {
            self.spacer(node, spot.along, &mut draft, env, diags);
        }
        let first_flag = self.out.flags.len() as u32;
        self.flags(node, env, diags);
        self.props(kind, node, &mut draft, env, diags);
        let does = self.does(kind, node, &draft, env, diags);
        let first_bound = self.out.bound.len() as u32;
        for (set, holes) in draft.bound.drain(..) {
            let start = self.out.holes.len() as u32;
            self.out.holes.extend(holes);
            let holes = start..self.out.holes.len() as u32;
            self.out.bound.push(BoundSet { set, holes });
        }
        let base = match draft.style {
            Some(style) => style,
            None => (self.styles.find(env.file, word, diags)).unwrap_or(StyleId::PLAIN),
        };
        if kind == Kind::Bar {
            self.bar_fill(node, base, env, diags);
        }
        let style = self.styles.own(base, mem::take(&mut draft.sets));
        if kind.is_control() && (draft.text.is_some() || kind == Kind::Field) {
            self.styles.label(style);
        }
        if kind == Kind::Prompt {
            for part in [node::Part::Cap, node::Part::Icon] {
                self.styles.cap(style, part);
            }
        }
        let at = self.out.steps.len();
        let flags = first_flag..self.out.flags.len() as u32;
        self.out.steps.push(Step::Node(TemplateNode {
            kind,
            end: 0,
            name: name.filter(|_| !spot.highlight),
            mark,
            style,
            component: env
                .component
                .map(|(component, _)| component.name.text.clone()),
            text: draft.text,
            show: draft.show,
            keeps_room: draft.keeps_room,
            disabled: draft.disabled,
            selected: draft.selected,
            flags,
            bound: first_bound..self.out.bound.len() as u32,
            group: draft.group.take(),
            stagger: draft.stagger,
            watch: draft.watch,
            shortcut: draft.shortcut,
            stands: draft.stands,
            parts_first: draft.parts_first,
            does,
        }));
        let mut inner = Kin::new();
        if let Some(assign) = draft.highlight {
            self.highlight(assign, mark, env, spot, diags);
        }
        if !kind.holds_nodes()
            && let Some(item) = node.items.first()
        {
            let span = item.span();
            let message = format!("a `{word}` holds no nodes: put both in a `row`, or a `stack`");
            diags.add(source, span, codes::UI_BAD_PROPERTY, message);
        }
        let across = match &draft.axis {
            Some(across) => *across,
            None => kind == Kind::Row || kind.is_control(),
        };
        let spot = Spot {
            along: match kind {
                Kind::Stack => Along::Both,
                _ if across => Along::Across,
                _ => Along::Down,
            },
            seed: 0,
            depth: spot.depth + 1,
            top: Top::No,
            ..spot.clone()
        };
        self.items(&node.items, env, &spot, &mut inner, diags);
        let past = self.out.steps.len() as u32;
        if let Step::Node(node) = &mut self.out.steps[at] {
            node.end = past;
        }
    }

    /// Refuses a button or a widget without a name, unless its instances may give it one.
    fn unnamed(&mut self, node: &ast::Node, env: &Env<'_, 'a>, spot: &Spot, diags: &mut Diags) {
        let word = &node.kind.text;
        let (message, (file, span)) = match (&spot.top, env.instance) {
            (Top::Unnamed, None) => return,
            (Top::Unnamed, Some((file, span))) => {
                let component = self.source(file).slice(span);
                let message = format!(
                    "this `{component}` needs a name, because code hears its `{word}` by it: \
                     `{component} play {{ … }}`"
                );
                (message, (file, span))
            }
            _ => {
                let message = format!(
                    "a `{word}` needs a name, because code hears it by that: `{word} play`"
                );
                (message, (env.file, node.kind.span))
            }
        };
        diags.add(self.source(file), span, codes::UI_BAD_NAME, message);
    }
}

impl Spot {
    /// The view itself, where a file's own nodes go.
    fn top() -> Self {
        Self {
            along: Along::Both,
            list: None,
            seed: 0,
            cond: 0,
            depth: 0,
            top: Top::No,
            highlight: false,
            site: None,
        }
    }

    /// A level down, for nodes that are only checked.
    fn deeper(&self) -> Self {
        Self {
            depth: self.depth + 1,
            top: Top::No,
            ..self.clone()
        }
    }
}

impl Given {
    /// What stands in for what couldn't be read.
    fn any() -> Self {
        Self {
            expr: ExprId(0),
            ty: Type::Any,
            blame: None,
        }
    }
}

/// The place of an unnamed node or instance among those like it, from 0.
fn count_kin(kin: &mut Kin, like: u64) -> u64 {
    let count = kin.entry(like).or_default();
    *count += 1;
    u64::from(*count) - 1
}

/// Whether a component has a place for its instances' children.
fn has_slot(items: &[Item]) -> bool {
    items.iter().any(|item| match item {
        Item::Slot(_) => true,
        Item::Node(node) => has_slot(&node.items),
        Item::For(each) => has_slot(&each.items),
        Item::If(branch) => has_slot(&branch.then) || has_slot(&branch.other),
    })
}

/// Whether a component has one top node, which a named instance gives its name: it alone, or one in
/// each branch of its `if`s.
fn one_top(items: &[Item]) -> bool {
    match items {
        [Item::Node(_)] => true,
        _ => {
            !items.is_empty()
                && items.iter().all(|item| match item {
                    Item::If(branch) => [&branch.then, &branch.other]
                        .into_iter()
                        .all(|items| items.is_empty() || one_top(items)),
                    _ => false,
                })
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::codes;
    use crate::library::Library;
    use crate::testing::NoFiles;

    /// An exponential string-concatenation DAG (`C35`) is rejected promptly at compile time.
    #[test]
    fn c35_string_dag_bomb_is_rejected() {
        let mut src = String::from("data { s: \"a\" }\ncomponent C0(x) { text \"{x}{x}\" }\n");
        for level in 1..=35 {
            let prev = level - 1;
            let line = format!("component C{level}(x) {{ C{prev} {{ x: \"{{x}}{{x}}\" }} }}\n");
            src.push_str(&line);
        }
        src.push_str("C35 { x: \"{s}\" }\n");
        let mut lib = Library::new();
        let diags = lib
            .load("test.ui", &src, &mut NoFiles)
            .expect_err("DAG bomb must be rejected");
        let hit = diags.iter().any(|d| d.code == codes::UI_TOO_MANY_NODES);
        assert!(hit, "{diags:?}");
    }

    /// An exponential boolean-test DAG (`B40`) is rejected promptly at compile time.
    #[test]
    fn b40_test_dag_bomb_is_rejected() {
        let mut src =
            String::from("data { p: true }\ncomponent B0(p) { text \"x\" { show: {p == p} } }\n");
        for level in 1..=40 {
            let prev = level - 1;
            let line = format!("component B{level}(p) {{ B{prev} {{ p: {{p == p}} }} }}\n");
            src.push_str(&line);
        }
        src.push_str("B40 { p: {p} }\n");
        let mut lib = Library::new();
        let diags = lib
            .load("test.ui", &src, &mut NoFiles)
            .expect_err("DAG bomb must be rejected");
        let hit = diags.iter().any(|d| d.code == codes::UI_TOO_MANY_NODES);
        assert!(hit, "{diags:?}");
    }
}
