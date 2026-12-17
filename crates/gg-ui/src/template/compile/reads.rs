//! What a file's `data` declares, and what its nodes read of it: names, strings and tests.

use std::borrow::Cow;
use std::collections::HashMap;

use super::super::{Const, Expr, ExprId, Holds, List, Slot, Type};
use super::{Env, Given, Weaver};
use crate::ast::{self, Assign, Bound, DatumValue, Format, Op, OperandWhat, Said, What, Word};
use crate::codes;
use crate::diag::{Diags, Span, Text, brief, suggest};
use crate::elsewhere;
use crate::host::AssetKind;
use crate::style;
use crate::theme;
use crate::value::{Flat, Lit, Parts, Refusal};

/// The most names `data` declares, fields an item has and items a list shows.
const MOST_SLOTS: usize = 1024;
const MOST_FIELDS: usize = 64;
const MOST_SAMPLES: usize = 1024;

/// What a message calls an item's key, which may be any word.
const KEY: &str = "a key";

impl<'a> Weaver<'a> {
    /// Reads what `data` declares into the template's slots.
    pub(super) fn slots(&mut self, diags: &mut Diags) {
        let file = self.linked.files[0];
        let source = &file.source;
        let mut seen = HashMap::new();
        for datum in &file.data {
            if diags.full() {
                break;
            }
            let name = &datum.name;
            if self.out.slots.len() == MOST_SLOTS {
                let message = format!("`data` declares at most {MOST_SLOTS} names");
                diags.add(source, name.span, codes::UI_TOO_BIG, message);
                return;
            }
            if let Some(first) = seen.insert(&*name.text, name.span) {
                style::written_twice(&name.text, name.span, first, source, diags);
                continue;
            }
            if matches!(&*name.text, "true" | "false") {
                let message = format!("`{}` is a value, so it can't name data", name.text);
                diags.add(source, name.span, codes::UI_BAD_NAME, message);
                continue;
            }
            let holds = match &datum.value {
                DatumValue::One(parts) => {
                    let value = self.default(parts, source, "a default", diags);
                    if value.is_none() {
                        self.vague.insert(self.out.slots.len() as u16);
                    }
                    Holds::One(value.unwrap_or(Const::Number(0.0)))
                }
                DatumValue::List(samples, empty) => {
                    let mut list = self.list(samples, source, diags);
                    list.empty = *empty;
                    Holds::List(list)
                }
            };
            let slot = self.out.slots.len() as u16;
            self.push(Expr::Slot(slot));
            self.out.slots.push(Slot {
                name: name.text.clone(),
                holds,
            });
        }
    }

    /// The value that `parts` write out, for `what`: data's default, a field's or a parameter's.
    pub(super) fn default(
        &mut self,
        parts: &[ast::Part],
        source: &Text,
        what: &str,
        diags: &mut Diags,
    ) -> Option<Const> {
        if parts.is_empty() {
            return None;
        }
        let mut reads = |part: &ast::Part, diags: &mut Diags| {
            let message = format!("{what} reads nothing: write a value. `{{{{` is a brace");
            diags.add(source, part.span, codes::UI_BAD_VALUE, message);
            None
        };
        let flat = theme::flatten(parts, source, self.linked.tokens, diags, &mut reads)?;
        if let [
            Flat {
                lit: Lit::Word(word),
                span,
            },
        ] = flat.as_slice()
            && let Some(default) = elsewhere::default_of(word)
            && what != KEY
        {
            let message = format!(
                "{what} is a value, which gives the type: write {default}. If `{word}` is text, \
                 it goes in quotes"
            );
            diags.add(source, *span, codes::UI_BAD_VALUE, message);
            return None;
        }
        let value = match flat.as_slice() {
            [flat] => literal(&flat.lit),
            _ => image(&flat),
        };
        if let Some(Const::Image(name)) = &value {
            self.styles.names.id(AssetKind::Image, name);
        }
        if value.is_none() {
            let span = whole_span(&flat);
            let message = format!(
                "{what} is a number, `true` or `false`, text, a color, or an image, such as `image \
                 \"ui/coin.png\"`, not `{}`",
                brief(source.slice(span))
            );
            diags.add(source, span, codes::UI_BAD_VALUE, message);
        }
        value
    }

    pub(super) fn list(
        &mut self,
        samples: &[ast::Sample],
        source: &Text,
        diags: &mut Diags,
    ) -> List {
        let mut list = List::default();
        let mut keys: Vec<Const> = Vec::new();
        for sample in samples {
            if diags.full() {
                break;
            }
            if list.items.len() == MOST_SAMPLES || sample.fields.len() > MOST_FIELDS + 1 {
                let message = format!(
                    "a list in `data` has at most {MOST_SAMPLES} items, of at most {MOST_FIELDS} \
                     fields each"
                );
                diags.add(source, sample.span, codes::UI_TOO_BIG, message);
                return list;
            }
            let first = list.items.is_empty();
            let mut key = None;
            let mut values: Vec<_> = list.fields.iter().map(|(_, value)| value.clone()).collect();
            let mut seen = HashMap::new();
            for Assign { name, value } in &sample.fields {
                if diags.full() {
                    break;
                }
                if let Some(first) = seen.insert(&*name.text, name.span) {
                    style::written_twice(&name.text, name.span, first, source, diags);
                    continue;
                }
                let what = match &*name.text {
                    "key" => KEY,
                    _ => "a field",
                };
                let Some(given) = self.default(value, source, what, diags) else {
                    continue;
                };
                let span = value.first().map_or(name.span, |part| part.span);
                if &*name.text == "key" {
                    key = self.key(given, span, source, diags);
                    if let Some(key) = &key {
                        if keys.contains(key) {
                            let message = format!(
                                "another item has the key `{}`: an item's key is its own",
                                brief(source.slice(span))
                            );
                            diags.add(source, span, codes::UI_DUPLICATE_KEY, message);
                        }
                        if !first && matches!(key, Const::Number(_)) != list.numbered {
                            let message = "a list's keys are all numbers or all names";
                            diags.add(source, span, codes::UI_WRONG_TYPE, message);
                        }
                        keys.push(key.clone());
                    }
                    continue;
                }
                let at = list
                    .fields
                    .iter()
                    .position(|(field, _)| *field == name.text);
                match at {
                    None if first => {
                        values.push(given.clone());
                        list.fields.push((name.text.clone(), given));
                    }
                    None => {
                        let names = list.fields.iter().map(|(name, _)| &**name);
                        let message = format!(
                            "the list's first item names every field, with its type and its value \
                             where an item leaves it out, and has no `{}`{}",
                            name.text,
                            suggest(&name.text, names)
                        );
                        diags.add(source, name.span, codes::UI_NO_DATA, message);
                    }
                    Some(at) if given.ty().fits(list.fields[at].1.ty()) => values[at] = given,
                    Some(at) => {
                        let message = format!(
                            "`{}` is {} in the list's first item, and {} here",
                            name.text,
                            list.fields[at].1.ty().called(),
                            given.ty().called()
                        );
                        diags.add(source, span, codes::UI_WRONG_TYPE, message);
                    }
                }
            }
            if !seen.contains_key("key") {
                let message = "an item needs a `key`, a number or a name that no other item of the \
                               list has: `{ key: 1, … }`";
                diags.add(source, sample.span, codes::UI_BAD_VALUE, message);
            }
            let key = key.unwrap_or(Const::Number(0.0));
            if first {
                list.numbered = matches!(key, Const::Number(_));
            }
            list.items.push((key, values));
        }
        list
    }

    pub(super) fn key(
        &self,
        given: Const,
        span: Span,
        source: &Text,
        diags: &mut Diags,
    ) -> Option<Const> {
        let good = match &given {
            // Up to 2^53, each whole number is its own `f64`.
            Const::Number(number) => {
                number.fract() == 0.0 && (0.0..=9_007_199_254_740_992.0).contains(number)
            }
            Const::Text(name) => (1..=64).contains(&name.len()),
            _ => false,
        };
        if !good {
            let message = format!(
                "a key is a whole number from 0, or a name of at most 64 bytes, not `{}`",
                brief(source.slice(span))
            );
            diags.add(source, span, codes::UI_BAD_VALUE, message);
        }
        good.then_some(given)
    }

    /// What `name`, at `span`, stands for in `env`. `None`, reported, if it stands for nothing.
    pub(super) fn name(
        &mut self,
        name: &str,
        span: Span,
        env: &Env<'_, 'a>,
        diags: &mut Diags,
    ) -> Option<Given> {
        let source = self.source(env.file);
        let given = |expr, ty| Given {
            expr,
            ty,
            blame: None,
        };
        if let Some((item, field)) = name.split_once('.') {
            let Some((_, list)) = env.item.filter(|(known, _)| *known == item) else {
                if let Some(list) = self.listed(item, env) {
                    if field == "count" {
                        return Some(match list {
                            Some(list) => given(self.push(Expr::Count(list)), Type::Number),
                            None => given(self.constant(Const::Number(0.0)), Type::Any),
                        });
                    }
                    if list.is_some() {
                        let how = match elsewhere::counts(field) {
                            true => String::new(),
                            false => format!(
                                ", and nodes in `for one in {item} {{ … }}` read each one's fields"
                            ),
                        };
                        let message = format!(
                            "`{item}` is a list: `{{{item}.count}}` is how many items it has{how}"
                        );
                        diags.add(source, span, codes::UI_NO_DATA, message);
                        return None;
                    }
                }
                let message = match env.item {
                    Some((known, _)) => {
                        format!("`{item}` isn't the `for`'s item here: `{known}` is")
                    }
                    None => format!(
                        "`{item}` is no item here: nodes in `for {item} in … {{ … }}` have one"
                    ),
                };
                diags.add(source, span, codes::UI_NO_DATA, message);
                return None;
            };
            let Some(at) = list else {
                return Some(given(self.constant(Const::Number(0.0)), Type::Any));
            };
            let Holds::List(shape) = &self.out.slots[at as usize].holds else {
                return None;
            };
            if field == "key" {
                let ty = if shape.numbered {
                    Type::Number
                } else {
                    Type::Text
                };
                return Some(given(self.push(Expr::Key { list: at }), ty));
            }
            let fields = &shape.fields;
            if let Some(found) = fields.iter().position(|(known, _)| **known == *field) {
                let ty = fields[found].1.ty();
                let field = found as u16;
                return Some(given(self.push(Expr::Field { list: at, field }), ty));
            }
            let slot = &self.out.slots[at as usize].name;
            let message = match shape.items.is_empty() {
                true => format!(
                    "`{slot}` shows no item in `data`, so its fields aren't known: write `{slot}: \
                     empty [ {{ key: 1, {}: 0 }} ]`, and it starts with none all the same",
                    brief(field)
                ),
                false => {
                    let names = fields.iter().map(|(name, _)| &**name).chain(["key"]);
                    let near = suggest(field, names);
                    format!("`{slot}`'s items have no field `{}`{near}", brief(field))
                }
            };
            diags.add(source, span, codes::UI_NO_DATA, message);
            return None;
        }
        if env.item.is_some_and(|(item, _)| item == name) {
            let message =
                format!("`{name}` is an item: read a field of it, such as `{{{name}.key}}`");
            diags.add(source, span, codes::UI_WRONG_TYPE, message);
            return None;
        }
        if let Some((component, args)) = env.component {
            if let Some(&arg) = args.get(name) {
                self.note_read(arg.expr);
                return Some(arg);
            }
            let names = component.params.iter().map(|param| &*param.name.text);
            let message = format!(
                "`{}` isn't a parameter of `{}`, and a component reads only its parameters{}",
                brief(name),
                component.name.text,
                suggest(name, names)
            );
            diags.add(source, span, codes::UI_NO_DATA, message);
            return None;
        }
        let slots = &self.out.slots;
        if let Some(at) = slots.iter().position(|slot| *slot.name == *name) {
            let ty = match &slots[at].holds {
                _ if self.vague.contains(&(at as u16)) => Type::Any,
                Holds::One(value) => value.ty(),
                Holds::List(_) => Type::List(at as u16),
            };
            return Some(given(ExprId(at as u32), ty));
        }
        let near = suggest(name, slots.iter().map(|slot| &*slot.name));
        let how = match near.is_empty() {
            true => format!(
                ": declare it there with a default, such as `{0}: 0`, or a list's first item, \
                 `{0}: [ {{ key: 1 }} ]`",
                brief(name)
            ),
            false => near,
        };
        let message = format!("`data` declares no `{}`{how}", brief(name));
        diags.add(source, span, codes::UI_NO_DATA, message);
        None
    }

    /// The list that `name` stands for in `env`, if it's one: `Some(None)` for a parameter that may
    /// be.
    fn listed(&self, name: &str, env: &Env<'_, 'a>) -> Option<Option<u16>> {
        let ty = match env.component {
            Some((_, args)) => args.get(name)?.ty,
            None => {
                let at = self.out.slots.iter().position(|slot| *slot.name == *name)?;
                match &self.out.slots[at].holds {
                    Holds::List(_) => Type::List(at as u16),
                    Holds::One(_) => return None,
                }
            }
        };
        match ty {
            Type::List(list) => Some(Some(list)),
            Type::Any => Some(None),
            _ => None,
        }
    }

    /// Whether `name` stands for something in `env`, or reads an item.
    pub(super) fn knows(&self, name: &str, env: &Env<'_, 'a>) -> bool {
        name.contains('.')
            || match env.component {
                Some((_, args)) => args.contains_key(name),
                None => self.out.slots.iter().any(|slot| *slot.name == *name),
            }
    }

    /// What `part`, a binding or a string that reads, gives.
    pub(super) fn reading(
        &mut self,
        part: &ast::Part,
        env: &Env<'_, 'a>,
        diags: &mut Diags,
    ) -> Option<Lit> {
        match &part.what {
            What::Bound(bound, alpha) => {
                let given = self.bound(bound, env, diags)?;
                Some(Lit::Read {
                    expr: given.expr,
                    ty: given.ty,
                    alpha: *alpha,
                })
            }
            What::Said(said) => {
                let mut pieces = Vec::new();
                let mut whole = true;
                for piece in said {
                    match piece {
                        Said::Text(text) => {
                            let text = self.constant(Const::Text(text.clone()));
                            pieces.push((text, Format::Plain));
                        }
                        Said::Read(name, format) => match self.said(name, *format, env, diags) {
                            Some(expr) => pieces.push((expr, *format)),
                            None => whole = false,
                        },
                    }
                }
                if !whole {
                    return None;
                }
                let start = self.out.said.len() as u32;
                self.out.said.extend(pieces);
                let expr = self.push(Expr::Said(start..self.out.said.len() as u32));
                if !self.check_expr(expr, part.span, env, diags) {
                    return None;
                }
                Some(Lit::Read {
                    expr,
                    ty: Type::Text,
                    alpha: 1.0,
                })
            }
            _ => None,
        }
    }

    /// The name that a string reads, written in `format`.
    pub(super) fn said(
        &mut self,
        name: &Word,
        format: Format,
        env: &Env<'_, 'a>,
        diags: &mut Diags,
    ) -> Option<ExprId> {
        let given = self.name(&name.text, name.span, env, diags)?;
        let why = match (format, given.ty) {
            (_, Type::Any) => return Some(given.expr),
            (_, Type::List(_)) => "a string shows how many it has by its `count`",
            (_, Type::Color | Type::Image) => "a string shows numbers and text",
            (Format::Upper | Format::Lower, Type::Text) => return Some(given.expr),
            (Format::Upper | Format::Lower, _) => "`upper` and `lower` are for text",
            (Format::Plain, _) | (_, Type::Number) => return Some(given.expr),
            _ => "`%`, `.1` and `time` are for numbers",
        };
        let (file, span) = given.blame.unwrap_or((env.file, name.span));
        let message = format!(
            "`{}` is {}, and {why}",
            brief(&name.text),
            given.ty.called()
        );
        diags.add(self.source(file), span, codes::UI_WRONG_TYPE, message);
        None
    }

    pub(super) fn bound(
        &mut self,
        bound: &Bound,
        env: &Env<'_, 'a>,
        diags: &mut Diags,
    ) -> Option<Given> {
        let OperandWhat::Name(name) = &bound.left.what else {
            return None;
        };
        let left = self.name(name, bound.left.span, env, diags)?;
        let flag = |expr| {
            Some(Given {
                expr,
                ty: Type::Flag,
                blame: None,
            })
        };
        let Some((op, operand)) = &bound.test else {
            if !bound.not {
                if !self.check_expr(left.expr, bound.left.span, env, diags) {
                    return None;
                }
                return Some(left);
            }
            if !left.ty.fits(Type::Flag) {
                let (file, span) = left.blame.unwrap_or((env.file, bound.left.span));
                let message = format!(
                    "`!` turns a flag round, and `{}` is {}: test it, such as `{{{} == …}}`",
                    brief(name),
                    left.ty.called(),
                    brief(name)
                );
                diags.add(self.source(file), span, codes::UI_WRONG_TYPE, message);
                return None;
            }
            let not = self.push(Expr::Not(left.expr));
            if !self.check_expr(not, bound.left.span, env, diags) {
                return None;
            }
            return flag(not);
        };
        let literal = |weaver: &mut Self, value: Const| Given {
            ty: value.ty(),
            expr: weaver.constant(value),
            blame: None,
        };
        let right = match &operand.what {
            OperandWhat::Name(other) => {
                if left.ty == Type::Text && !self.knows(other, env) {
                    // `{tab == audio}`: more likely text without its quotes.
                    let message = format!(
                        "no data is named `{other}` here: text to compare with is in quotes, \
                         `\"{other}\"`"
                    );
                    let source = self.source(env.file);
                    diags.add(source, operand.span, codes::UI_NO_DATA, message);
                    return None;
                }
                self.name(other, operand.span, env, diags)?
            }
            OperandWhat::Number(number) => literal(self, Const::Number(*number)),
            OperandWhat::Flag(flag) => literal(self, Const::Flag(*flag)),
            OperandWhat::Text(text) => literal(self, Const::Text(text.clone())),
            OperandWhat::Color(color) => literal(self, Const::Color(*color)),
        };
        let blame = match (left.blame, right.blame) {
            (Some(blame), _) | (None, Some(blame)) => blame,
            (None, None) => (env.file, operand.span),
        };
        let ordered = !matches!(op, Op::Is | Op::IsNot);
        let wrong = [left, right].iter().find_map(|given| match given.ty {
            Type::List(_) => Some(
                "a list can't be tested, only how many items it has, such as `slots.count > 0`"
                    .to_owned(),
            ),
            ty if ordered && !ty.fits(Type::Number) => Some(format!(
                "`<` and `>` compare numbers, and this is {}",
                ty.called()
            )),
            _ if matches!(self.out.expr(given.expr), Expr::Said(_)) => Some(
                "text in pieces can't be tested: give the component the name itself, such as \
                 `{shape}`, not a string that reads it"
                    .to_owned(),
            ),
            _ => None,
        });
        let wrong = wrong.or_else(|| {
            (!left.ty.fits(right.ty)).then(|| {
                format!(
                    "`{}` is {}, and it's compared with {}",
                    brief(name),
                    left.ty.called(),
                    right.ty.called()
                )
            })
        });
        if let Some(message) = wrong {
            let (file, span) = blame;
            diags.add(self.source(file), span, codes::UI_WRONG_TYPE, message);
            return None;
        }
        let test = self.push(Expr::Test(*op, left.expr, right.expr));
        if !self.check_expr(test, bound.left.span, env, diags) {
            return None;
        }
        flag(test)
    }

    pub(super) fn flat(
        &mut self,
        parts: &[ast::Part],
        env: &Env<'_, 'a>,
        diags: &mut Diags,
    ) -> Option<Vec<Flat>> {
        // What couldn't be read, as was reported.
        if parts.is_empty() {
            return None;
        }
        let source = self.source(env.file);
        let tokens = self.linked.tokens;
        theme::flatten(parts, source, tokens, diags, &mut |part, diags| {
            self.reading(part, env, diags)
        })
    }

    /// `flat` with each parameter that's given a word, `true` or `false` read as if that were
    /// written there. So is one that's given a number, for `numbers`, where data can't give one.
    ///
    /// So a parameter gives what data can't, such as a style's name or where things are aligned.
    pub(super) fn known<'f>(&self, flat: &'f [Flat], numbers: bool) -> Cow<'f, [Flat]> {
        let value = |flat: &Flat| match flat.lit {
            Lit::Read {
                expr, alpha: 1.0, ..
            } if self.homes.contains_key(&expr) => match self.out.expr(expr) {
                Expr::Const(Const::Text(word)) => Some(Lit::Word(word.clone())),
                Expr::Const(Const::Flag(true)) => Some(Lit::Word("true".into())),
                Expr::Const(Const::Flag(false)) => Some(Lit::Word("false".into())),
                Expr::Const(Const::Number(number)) if numbers => Some(Lit::Number(*number)),
                _ => None,
            },
            _ => None,
        };
        if !flat.iter().any(|flat| value(flat).is_some()) {
            return Cow::Borrowed(flat);
        }
        let known = flat.iter().map(|flat| Flat {
            lit: value(flat).unwrap_or_else(|| flat.lit.clone()),
            span: flat.span,
        });
        Cow::Owned(known.collect())
    }

    /// Reports why `flat` can't be what it's given to: at the argument, if that's what is wrong.
    ///
    /// A parameter that may be anything is never wrong. It's read again where it's given something.
    pub(super) fn refuse(
        &self,
        refusal: Refusal,
        flat: &[Flat],
        env: &Env<'_, 'a>,
        diags: &mut Diags,
    ) {
        let Refusal {
            span,
            code,
            mut message,
        } = refusal;
        let mut place = (env.file, span);
        let read = flat.iter().find(|flat| flat.span == span);
        match read.map(|flat| &flat.lit) {
            Some(Lit::Read { ty: Type::Any, .. }) => return,
            // The word that a parameter gave, not the parameter.
            Some(Lit::Read { expr, .. }) if self.homes.contains_key(expr) => {
                if let Expr::Const(Const::Text(word)) = self.out.expr(*expr) {
                    let here = format!("not `{}`", brief(self.source(env.file).slice(span)));
                    message = message.replacen(&here, &format!("not `{}`", brief(word)), 1);
                }
            }
            _ => {}
        }
        if let Some(Lit::Read { expr: read, .. }) = read.map(|flat| &flat.lit)
            && let Some((component, args)) = env.component
            && let Some((name, blame)) = args.iter().find_map(|(name, arg)| {
                let blame = arg.blame.filter(|_| arg.expr == *read)?;
                Some((name, blame))
            })
        {
            place = blame;
            let component = &component.name.text;
            message = format!("`{component}` gives its `{name}` to a property: {message}");
        }
        // A bare name where data's is meant.
        if let Some(Lit::Word(word)) = read.map(|flat| &flat.lit)
            && self.source(env.file).slice(span) == &**word
            && match word.split_once('.') {
                Some((item, _)) => {
                    env.item.is_some_and(|(known, _)| known == item)
                        || self.listed(item, env).is_some()
                }
                None => self.knows(word, env),
            }
        {
            message += &format!("; did you mean `{{{word}}}`?");
        }
        diags.add(self.source(place.0), place.1, code, message);
    }

    /// The one value that `assign` gives, as `want`. `None`, reported, if it isn't one.
    pub(super) fn one(
        &mut self,
        assign: &Assign,
        want: Type,
        env: &Env<'_, 'a>,
        diags: &mut Diags,
    ) -> Option<ExprId> {
        let flat = self.flat(&assign.value, env, diags)?;
        let found = self.one_of(&assign.name.text, &flat, want, env);
        match found {
            Ok(expr) => {
                if want == Type::Image {
                    self.note_images(expr);
                }
                Some(expr)
            }
            Err(refusal) => {
                self.refuse(refusal, &flat, env, diags);
                None
            }
        }
    }

    pub(super) fn one_of(
        &mut self,
        name: &str,
        flat: &[Flat],
        want: Type,
        env: &Env<'_, 'a>,
    ) -> Result<ExprId, Refusal> {
        let takes = match want {
            Type::Flag => "`true`, `false`, a flag or a test, such as `{gold > 0}`",
            Type::Number => "a number, or data that is one, such as `{health}`",
            Type::Image => "an image's path, ID or name, or data that is one, such as `{icon}`",
            _ => "text, such as `\"{name}\"`",
        };
        let mut parts = Parts::new(name, takes, self.source(env.file), flat);
        if want == Type::Image && flat.len() == 2 {
            parts.eat("image");
        }
        let part = parts.any()?;
        let value = match (&part.lit, want) {
            (
                &Lit::Read {
                    expr,
                    ty,
                    alpha: 1.0,
                },
                _,
            ) if ty.fits(want) => {
                parts.end()?;
                return Ok(expr);
            }
            (Lit::Word(name) | Lit::Text(name), Type::Image) if !name.is_empty() => {
                Const::Image(name.clone())
            }
            (Lit::Word(text) | Lit::Text(text), Type::Text) => Const::Text(text.clone()),
            (lit, _) => match literal(lit) {
                Some(value) if value.ty() == want => value,
                _ => return Err(parts.refuse(Some(part))),
            },
        };
        parts.end()?;
        Ok(self.constant(value))
    }

    /// Adds the images that `expr`, an image's name, has in the file to those it needs.
    pub(super) fn note_images(&mut self, expr: ExprId) {
        let template = &self.out;
        let names = &mut self.styles.names;
        let mut note = |value: &Const| {
            if let Const::Text(name) | Const::Image(name) = value
                && !name.is_empty()
            {
                names.id(AssetKind::Image, name);
            }
        };
        let holds = |slot: u16| template.slots.get(slot as usize).map(|slot| &slot.holds);
        match template.expr(expr) {
            Expr::Const(value) => note(value),
            Expr::Slot(slot) => {
                if let Some(Holds::One(value)) = holds(*slot) {
                    note(value);
                }
            }
            Expr::Field { list, field } => {
                if let Some(Holds::List(list)) = holds(*list) {
                    for (_, values) in &list.items {
                        values.get(*field as usize).into_iter().for_each(&mut note);
                    }
                }
            }
            _ => {}
        }
    }
}

/// The value a part is by itself.
pub(super) fn literal(lit: &Lit) -> Option<Const> {
    Some(match lit {
        Lit::Number(number) => Const::Number(*number),
        Lit::Word(word) => match &**word {
            "true" => Const::Flag(true),
            "false" => Const::Flag(false),
            _ => Const::Text(word.clone()),
        },
        Lit::Text(text) => Const::Text(text.clone()),
        Lit::Color(color) => Const::Color(*color),
        Lit::Ems(_) | Lit::Percent(_) | Lit::Read { .. } => return None,
    })
}

/// `image "ui/coin.png"`.
pub(super) fn image(flat: &[Flat]) -> Option<Const> {
    match flat {
        [
            Flat {
                lit: Lit::Word(image),
                ..
            },
            Flat {
                lit: Lit::Word(name) | Lit::Text(name),
                ..
            },
        ] if &**image == "image" => Some(Const::Image(name.clone())),
        _ => None,
    }
}

pub(super) fn whole_span(flat: &[Flat]) -> Span {
    let ends = flat.first().zip(flat.last());
    ends.map_or_else(Span::default, |(first, last)| first.span.to(last.span))
}
