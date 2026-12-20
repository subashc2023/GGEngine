//! Themes: tokens over the default theme's, each resolved to the parts it stands for.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::ast::{Assign, Part, Said, Unit, What};
use crate::codes;
use crate::diag::{Diags, Text, brief, nearest};
use crate::elsewhere;
use crate::syntax;
use crate::value::{self, Flat, Lit, MOST_PARTS};

/// A theme's most tokens.
const MOST_TOKENS: usize = 4096;

/// How many tokens a token may go through to its value.
const MOST_ALIASES: usize = 16;

/// A `.theme` file, parsed.
#[derive(Clone, Debug)]
pub(crate) struct Theme {
    pub(crate) source: Text,
    tokens: Arc<[Assign]>,
}

impl Theme {
    pub(crate) fn parse(source: Text, diags: &mut Diags) -> Self {
        let mut tokens = syntax::parse_theme(&source, diags);
        if let Some(past) = tokens.get(MOST_TOKENS) {
            let message = format!("a theme holds at most {MOST_TOKENS} tokens");
            diags.add(&source, past.name.span, codes::UI_TOO_BIG, message);
            tokens.truncate(MOST_TOKENS);
        }
        Self {
            source,
            tokens: tokens.into(),
        }
    }

    /// Reports each of its tokens that nothing in `reads` is and that may stand for one of
    /// `default`'s, as `color.acent` does.
    ///
    /// A theme may have tokens of its own, so one that's read is right however it's spelled.
    pub(crate) fn misspelled(&self, default: &Self, reads: &HashSet<&str>, diags: &mut Diags) {
        let names: Vec<_> = (default.tokens.iter())
            .map(|token| &*token.name.text)
            .collect();
        for Assign { name, .. } in &*self.tokens {
            if names.contains(&&*name.text) || reads.contains(&*name.text) {
                continue;
            }
            let like = like(&name.text, &names);
            if let Some(like) = like.first() {
                let message = format!(
                    "nothing reads `{}`, so it changes nothing; did you mean `{like}`?",
                    name.text
                );
                diags.add(&self.source, name.span, codes::UI_NO_TOKEN, message);
            }
        }
    }

    /// Where the value it gives token `name` is.
    pub(crate) fn place(&self, name: &str) -> Option<(u32, u32)> {
        let token = self.tokens.iter().find(|token| *token.name.text == *name)?;
        Some(token.place().place(&self.source.text))
    }
}

/// Every token of the run's theme over the default's, each the parts it stands for.
#[derive(Clone, Debug, Default)]
pub(crate) struct Tokens(Arc<HashMap<Arc<str>, Vec<Lit>>>);

impl Tokens {
    /// Resolves `over`'s tokens over `default`'s. A token of the default's that names another
    /// follows what `over` makes of it.
    ///
    /// A token that `over` changes keeps the default's form, so every style that reads it still
    /// can: a color stays a color.
    pub(crate) fn resolve(default: &Theme, over: Option<&Theme>, diags: &mut Diags) -> Self {
        let alone = over.map(|_| Self::resolve(default, None, diags));
        let mut written = HashMap::new();
        for theme in [Some(default), over].into_iter().flatten() {
            let mut given = HashMap::new();
            for token in &*theme.tokens {
                if diags.full() {
                    break;
                }
                let name = &*token.name.text;
                if let Some(first) = given.insert(name, token.name.span) {
                    let (line, _) = first.place(&theme.source.text);
                    let message =
                        format!("`{name}` is given on line {line} already: keep one of the two");
                    diags.add(
                        &theme.source,
                        token.name.span,
                        codes::UI_DUPLICATE_NAME,
                        message,
                    );
                }
                written.insert(name, (theme, token));
            }
        }
        let mut resolving = Resolving {
            written,
            done: HashMap::new(),
            failed: HashSet::new(),
            path: Vec::new(),
            told: alone.as_ref().map(|_| default),
            diags,
        };
        // In the files' order, so a cycle is told at the same token each time.
        for theme in [Some(default), over].into_iter().flatten() {
            for token in &*theme.tokens {
                resolving.token(&token.name.text);
            }
        }
        let tokens = Self(Arc::new(resolving.done));
        if let (Some(over), Some(alone)) = (over, &alone) {
            for token in &*over.tokens {
                let name = &*token.name.text;
                if let (Some(was), Some(is)) = (alone.get(name), tokens.get(name)) {
                    check_form(over, token, was, is, diags);
                }
            }
        }
        tokens
    }

    pub(crate) fn get(&self, name: &str) -> Option<&[Lit]> {
        self.0.get(name).map(Vec::as_slice)
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = (&str, &[Lit])> {
        self.0.iter().map(|(name, lits)| (&**name, lits.as_slice()))
    }
}

/// Refuses `token` of `theme`, resolved to `is`, if the default theme's `was` has another form.
fn check_form(theme: &Theme, token: &Assign, was: &[Lit], is: &[Lit], diags: &mut Diags) {
    let flats = |lits: &[Lit]| -> Vec<Flat> {
        let span = token.name.span;
        let flat = |lit: &Lit| Flat {
            span,
            lit: lit.clone(),
        };
        lits.iter().map(flat).collect()
    };
    let moves = |lits: &[Lit]| value::motion("", &flats(lits), &theme.source).is_ok();
    let same = match moves(was) {
        true => moves(is),
        false => was.len() == is.len() && was.iter().zip(is).all(|(was, is)| was.like(is)),
    };
    if same {
        return;
    }
    let called = |lits: &[Lit]| {
        let called: Vec<_> = lits.iter().map(Lit::called).collect();
        called.join(", then ")
    };
    let wanted = match moves(was) {
        true => "a motion, such as `ease 0.2`".to_owned(),
        false => called(was),
    };
    let nothing: Option<Vec<_>> = was.iter().map(Lit::nothing).collect();
    let given = match (was, is) {
        ([Lit::Color(_)], [Lit::Word(word)]) if let Some(hex) = elsewhere::color(word) => {
            format!("the word `{word}`, which is `{hex}` here")
        }
        (_, [Lit::Word(none)]) if &**none == "none" => match nothing {
            Some(nothing) => format!("the word `none`. For none, write `{}`", nothing.join(" ")),
            None => "the word `none`".to_owned(),
        },
        _ if moves(is) => "a motion".to_owned(),
        _ => called(is),
    };
    let span = token.value.first().map_or(token.name.span, |first| {
        let last = token.value.last().unwrap_or(first);
        first.span.to(last.span)
    });
    let message = format!(
        "`{}` is {} in the default theme, and the styles that read it need that: this is {}",
        token.name.text, wanted, given
    );
    diags.add(&theme.source, span, codes::UI_BAD_VALUE, message);
}

/// Tokens being resolved, each once.
struct Resolving<'a> {
    written: HashMap<&'a str, (&'a Theme, &'a Assign)>,
    done: HashMap<Arc<str>, Vec<Lit>>,
    /// Those that can't be, as was reported, so a circle is told of once.
    failed: HashSet<&'a str>,
    /// The tokens that lead to the one being resolved.
    path: Vec<&'a str>,
    /// The default theme, if its own faults were told. One that its tokens have besides is of the
    /// form of a token the other theme gives, which [`check_form`] tells there.
    told: Option<&'a Theme>,
    diags: &'a mut Diags,
}

impl<'a> Resolving<'a> {
    /// Resolves token `name`, and those it names first. One that can't be is left out, reported.
    fn token(&mut self, name: &str) {
        if self.done.contains_key(name) || self.failed.contains(name) {
            return;
        }
        let Some((&name, &(theme, token))) = self.written.get_key_value(name) else {
            return;
        };
        self.path.push(name);
        for part in &token.value {
            let What::Token(next, _) = &part.what else {
                continue;
            };
            if self.path.contains(&&**next) {
                let message = format!("`{name}` leads back to itself through `${next}`");
                self.diags
                    .add(&theme.source, part.span, codes::UI_CYCLE, message);
            } else if self.path.len() == MOST_ALIASES {
                let message = format!("`{name}` goes through more than {MOST_ALIASES} tokens");
                self.diags
                    .add(&theme.source, part.span, codes::UI_TOO_BIG, message);
            } else {
                self.token(next);
                if self.failed.contains(name) {
                    return;
                }
                continue;
            }
            self.failed.extend(self.path.drain(..));
            return;
        }
        self.path.pop();
        // It couldn't be read, as was told.
        if token.value.is_empty() {
            self.failed.insert(name);
            return;
        }
        let failed = |part: &Part| match &part.what {
            What::Token(next, _) => self.failed.contains(&**next),
            _ => false,
        };
        if self.failed.contains(name) || token.value.iter().any(failed) {
            self.failed.insert(name);
            return;
        }
        let mut again = Diags::default();
        let diags = match self.told {
            Some(told) if std::ptr::eq(told, theme) => &mut again,
            _ => &mut *self.diags,
        };
        let flat = flatten_map(
            &token.value,
            &theme.source,
            &self.done,
            diags,
            &mut |part, diags| {
                let message = "a theme reads no data. Write `{{` for a brace";
                diags.add(&theme.source, part.span, codes::UI_BAD_VALUE, message);
                None
            },
        );
        match flat {
            Some(flat) => {
                let lits = flat.into_iter().map(|flat| flat.lit).collect();
                self.done.insert(name.into(), lits);
            }
            None => drop(self.failed.insert(name)),
        }
    }
}

/// Those of `names`, tokens', that `name` may stand for: the one most like it, or else those that
/// end in it, such as `color.accent` for `accent`.
///
/// Among tokens of one group, only what's after the group counts: `color.brand` isn't
/// `color.black`.
pub(crate) fn like<'a>(name: &str, names: &[&'a str]) -> Vec<&'a str> {
    let group = name.rfind('.').map_or("", |dot| &name[..=dot]);
    let known = names.iter().any(|known| known.starts_with(group));
    let group = if known { group } else { "" };
    let kin = names
        .iter()
        .filter_map(|known| Some((known.strip_prefix(group)?, *known)));
    let near = nearest(&name[group.len()..], kin.clone().map(|(own, _)| own));
    if let Some((_, near)) = kin.clone().find(|(own, _)| Some(*own) == near) {
        return vec![near];
    }
    let ends = |known: &&&str| {
        known
            .strip_suffix(name)
            .is_some_and(|start| start.ends_with('.'))
    };
    names.iter().filter(ends).take(3).copied().collect()
}

/// `parts` with each token made the parts it stands for. `reads` gives a part that reads data.
///
/// `None`, reported, if a part can't be resolved.
pub(crate) fn flatten(
    parts: &[Part],
    source: &Text,
    tokens: &Tokens,
    diags: &mut Diags,
    reads: &mut dyn FnMut(&Part, &mut Diags) -> Option<Lit>,
) -> Option<Vec<Flat>> {
    flatten_map(parts, source, &tokens.0, diags, reads)
}

fn flatten_map(
    parts: &[Part],
    source: &Text,
    tokens: &HashMap<Arc<str>, Vec<Lit>>,
    diags: &mut Diags,
    reads: &mut dyn FnMut(&Part, &mut Diags) -> Option<Lit>,
) -> Option<Vec<Flat>> {
    let mut flat = Vec::new();
    let mut whole = true;
    for part in parts {
        let span = part.span;
        if flat.len() >= MOST_PARTS {
            let message = format!("a value has at most {MOST_PARTS} parts");
            diags.add(source, span, codes::UI_BAD_VALUE, message);
            return None;
        }
        let lit = match &part.what {
            What::Number(number, Unit::Canvas) => Some(Lit::Number(*number)),
            What::Number(number, Unit::Em) => Some(Lit::Ems(*number)),
            What::Number(number, Unit::Percent) => Some(Lit::Percent(*number)),
            What::Word(word) => Some(Lit::Word(word.clone())),
            What::Color(color) => Some(Lit::Color(*color)),
            What::Said(said) => match said.as_slice() {
                [Said::Text(text)] => Some(Lit::Text(text.clone())),
                _ => reads(part, diags),
            },
            What::Bound(..) => reads(part, diags),
            What::List(_) => {
                let message = "a list goes only in `options` and in `data`";
                diags.add(source, span, codes::UI_BAD_VALUE, message);
                None
            }
            What::Token(name, alpha) => {
                let Some(lits) = tokens.get(name).map(Vec::as_slice) else {
                    let names = tokens.keys().map(|name| &**name);
                    // The map's order is each run's own, so ties go by name.
                    let mut names: Vec<_> = names.collect();
                    names.sort_unstable();
                    let like: Vec<_> = (like(name, &names).iter())
                        .map(|like| format!("`${like}`"))
                        .collect();
                    let near = match like.is_empty() {
                        true => String::new(),
                        false => format!("; did you mean {}?", like.join(" or ")),
                    };
                    let message = format!("no theme gives `${}`{near}", brief(name));
                    diags.add(source, span, codes::UI_NO_TOKEN, message);
                    whole = false;
                    continue;
                };
                match lits {
                    [Lit::Color(color)] => Some(Lit::Color(color.with_w(color.w * alpha))),
                    _ if *alpha != 1.0 => {
                        let called = lits.first().map_or("nothing", Lit::called);
                        let message = format!(
                            "`@` multiplies a color's alpha, and `${name}` starts with {called}"
                        );
                        diags.add(source, span, codes::UI_BAD_VALUE, message);
                        None
                    }
                    _ => {
                        flat.extend(lits.iter().map(|lit| Flat {
                            span,
                            lit: lit.clone(),
                        }));
                        continue;
                    }
                }
            }
        };
        match lit {
            Some(lit) => flat.push(Flat { span, lit }),
            None => whole = false,
        }
    }
    whole.then_some(flat)
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;

    use super::*;

    /// A cycle or alias limit in a child token drains `path` and aborts ancestors immediately,
    /// instead of continuing sibling `$token` parts at depth 0.
    #[test]
    fn failed_cycle_aborts_ancestor_and_bounds_recursion() {
        let mut src = String::new();
        // Chained tokens where each first part cycles (`c_i: $c_i`) before referencing `$t_{i+1}`.
        for i in 0..200 {
            writeln!(src, "t{i}: $c{i} $t{}", i + 1).expect("write");
            writeln!(src, "c{i}: $c{i}").expect("write");
        }
        src.push_str("t200: 1\n");

        let mut parse_diags = Diags::default();
        let theme = Theme::parse(
            Text {
                path: "chain.theme".into(),
                text: src.into(),
            },
            &mut parse_diags,
        );
        assert!(parse_diags.is_empty(), "{parse_diags:?}");

        // Resolving `t0` alone must abort as soon as `c0` cycles, never recursing into `t1..t200`.
        let mut diags = Diags::default();
        let written: HashMap<&str, (&Theme, &Assign)> = theme
            .tokens
            .iter()
            .map(|token| (&*token.name.text, (&theme, token)))
            .collect();
        let mut resolving = Resolving {
            written,
            done: HashMap::new(),
            failed: HashSet::new(),
            path: Vec::new(),
            told: None,
            diags: &mut diags,
        };
        resolving.token("t0");
        assert!(resolving.path.is_empty(), "path left clean");
        assert!(resolving.failed.contains("t0") && resolving.failed.contains("c0"));
        assert!(
            !resolving.failed.contains("t1") && !resolving.done.contains_key("t200"),
            "ancestor must not continue into sibling `$t1` after path drain"
        );
        let found = diags.finish("chain.theme");
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].code, codes::UI_CYCLE);

        // Full resolution of the whole theme also finishes cleanly with `t200` resolved.
        let mut full_diags = Diags::default();
        let tokens = Tokens::resolve(&theme, None, &mut full_diags);
        assert!(tokens.get("t200").is_some());
        assert!(tokens.get("t0").is_none());
        let found = full_diags.finish("chain.theme");
        assert!(found.iter().any(|diag| diag.code == codes::UI_CYCLE));
    }

    /// Hitting `MOST_ALIASES` on a child token also aborts the ancestor instead of continuing to
    /// sibling tokens with an empty path.
    #[test]
    fn alias_limit_aborts_ancestor_sibling_resolution() {
        let mut src = String::from("root: $a0 $sibling\nsibling: 42\n");
        for i in 0..MOST_ALIASES {
            writeln!(src, "a{i}: $a{}", i + 1).expect("write");
        }
        writeln!(src, "a{MOST_ALIASES}: 1").expect("write");

        let mut parse_diags = Diags::default();
        let theme = Theme::parse(
            Text {
                path: "deep.theme".into(),
                text: src.into(),
            },
            &mut parse_diags,
        );
        assert!(parse_diags.is_empty(), "{parse_diags:?}");

        let mut diags = Diags::default();
        let written: HashMap<&str, (&Theme, &Assign)> = theme
            .tokens
            .iter()
            .map(|token| (&*token.name.text, (&theme, token)))
            .collect();
        let mut resolving = Resolving {
            written,
            done: HashMap::new(),
            failed: HashSet::new(),
            path: Vec::new(),
            told: None,
            diags: &mut diags,
        };
        resolving.token("root");
        assert!(resolving.path.is_empty());
        assert!(resolving.failed.contains("root"));
        assert!(
            !resolving.done.contains_key("sibling"),
            "must abort `root` rather than resolving `$sibling` at depth 0"
        );
        let found = diags.finish("deep.theme");
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].code, codes::UI_TOO_BIG);
    }
}
