//! Themes: tokens over the default theme's, each resolved to the parts it stands for.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::ast::{Assign, Part, Said, Unit, What};
use crate::diag::{Diags, Text, brief, suggest};
use crate::syntax;
use crate::value::{self, Flat, Lit, MOST_PARTS};

/// A theme's most tokens.
const MOST_TOKENS: usize = 4096;

/// How many tokens a token may go through to its value.
const MOST_ALIASES: usize = 16;

/// A `.theme` file, parsed.
#[derive(Debug)]
pub(crate) struct Theme {
    pub(crate) source: Text,
    tokens: Vec<Assign>,
}

impl Theme {
    pub(crate) fn parse(source: Text, diags: &mut Diags) -> Self {
        let mut tokens = syntax::parse_theme(&source, diags);
        if let Some(past) = tokens.get(MOST_TOKENS) {
            let message = format!("a theme holds at most {MOST_TOKENS} tokens");
            diags.add(&source, past.name.span, "ui.too_big", message);
            tokens.truncate(MOST_TOKENS);
        }
        Self { source, tokens }
    }

    /// Where the value it gives token `name` is.
    pub(crate) fn place(&self, name: &str) -> Option<(u32, u32)> {
        let token = self.tokens.iter().find(|token| *token.name.text == *name)?;
        Some(token.place().place(&self.source.text))
    }
}

/// Every token of the run's theme over the default's, each the parts it stands for.
#[derive(Debug, Default)]
pub(crate) struct Tokens(HashMap<Arc<str>, Vec<Lit>>);

impl Tokens {
    /// Resolves `over`'s tokens over `default`'s. A token of the default's that names another
    /// follows what `over` makes of it.
    ///
    /// A token that `over` changes keeps the default's form, so every style that reads it still
    /// can: a color stays a color.
    pub(crate) fn resolve(default: &Theme, over: Option<&Theme>, diags: &mut Diags) -> Self {
        let mut written = HashMap::new();
        for theme in [Some(default), over].into_iter().flatten() {
            let mut given = HashMap::new();
            for token in &theme.tokens {
                if diags.full() {
                    break;
                }
                let name = &*token.name.text;
                if let Some(first) = given.insert(name, token.name.span) {
                    let (line, _) = first.place(&theme.source.text);
                    let message =
                        format!("`{name}` is given on line {line} already: keep one of the two");
                    diags.add(&theme.source, token.name.span, "ui.duplicate_name", message);
                }
                written.insert(name, (theme, token));
            }
        }
        let mut resolving = Resolving {
            written,
            done: Self::default(),
            failed: HashSet::new(),
            path: Vec::new(),
            diags,
        };
        // In the files' order, so a cycle is told at the same token each time.
        for theme in [Some(default), over].into_iter().flatten() {
            for token in &theme.tokens {
                resolving.token(&token.name.text);
            }
        }
        let tokens = resolving.done;
        if let Some(over) = over {
            let mut alone = Diags::default();
            let default_alone = Self::resolve(default, None, &mut alone);
            for token in &over.tokens {
                let name = &*token.name.text;
                if let (Some(was), Some(is)) = (default_alone.get(name), tokens.get(name)) {
                    check_form(over, token, was, is, diags);
                }
            }
        }
        tokens
    }

    pub(crate) fn get(&self, name: &str) -> Option<&[Lit]> {
        self.0.get(name).map(Vec::as_slice)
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
    let form = |lits: &[Lit]| match moves(lits) {
        true => "a motion, such as `ease 0.2`".to_owned(),
        false => (lits.iter().map(Lit::called))
            .collect::<Vec<_>>()
            .join(", then "),
    };
    let span = token.value.first().map_or(token.name.span, |first| {
        let last = token.value.last().unwrap_or(first);
        first.span.to(last.span)
    });
    let message = format!(
        "`{}` is {} in the default theme, and the styles that read it need that: this is {}",
        token.name.text,
        form(was),
        form(is)
    );
    diags.add(&theme.source, span, "ui.bad_value", message);
}

/// Tokens being resolved, each once.
struct Resolving<'a> {
    written: HashMap<&'a str, (&'a Theme, &'a Assign)>,
    done: Tokens,
    /// Those that can't be, as was reported, so a circle is told of once.
    failed: HashSet<&'a str>,
    /// The tokens that lead to the one being resolved.
    path: Vec<&'a str>,
    diags: &'a mut Diags,
}

impl<'a> Resolving<'a> {
    /// Resolves token `name`, and those it names first. One that can't be is left out, reported.
    fn token(&mut self, name: &str) {
        if self.done.0.contains_key(name) || self.failed.contains(name) {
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
                    .add(&theme.source, part.span, "ui.cycle", message);
            } else if self.path.len() == MOST_ALIASES {
                let message = format!("`{name}` goes through more than {MOST_ALIASES} tokens");
                self.diags
                    .add(&theme.source, part.span, "ui.too_big", message);
            } else {
                self.token(next);
                continue;
            }
            self.failed.extend(self.path.drain(..));
            return;
        }
        // Empty if it led to a circle.
        self.path.pop();
        let failed = |part: &Part| match &part.what {
            What::Token(next, _) => self.failed.contains(&**next),
            _ => false,
        };
        if self.failed.contains(name) || token.value.iter().any(failed) {
            self.failed.insert(name);
            return;
        }
        let flat = flatten(
            &token.value,
            &theme.source,
            &self.done,
            self.diags,
            &mut |part, diags| {
                let message = "a theme reads no data. Write `{{` for a brace";
                diags.add(&theme.source, part.span, "ui.bad_value", message);
                None
            },
        );
        match flat {
            Some(flat) => {
                let lits = flat.into_iter().map(|flat| flat.lit).collect();
                self.done.0.insert(name.into(), lits);
            }
            None => drop(self.failed.insert(name)),
        }
    }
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
    let mut flat = Vec::new();
    let mut whole = true;
    for part in parts {
        let span = part.span;
        if flat.len() >= MOST_PARTS {
            let message = format!("a value has at most {MOST_PARTS} parts");
            diags.add(source, span, "ui.bad_value", message);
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
                diags.add(source, span, "ui.bad_value", message);
                None
            }
            What::Token(name, alpha) => {
                let Some(lits) = tokens.get(name) else {
                    let names = tokens.0.keys().map(|name| &**name);
                    // The map's order is each run's own, so ties go by name.
                    let mut names: Vec<_> = names.collect();
                    names.sort_unstable();
                    let message =
                        format!("no theme gives `${}`{}", brief(name), suggest(name, names));
                    diags.add(source, span, "ui.no_token", message);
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
                        diags.add(source, span, "ui.bad_value", message);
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
