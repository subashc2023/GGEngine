//! Parses UI files and themes into [`ast`](crate::ast), going on after each fault to find more.
//!
//! It looks nothing up, so a name no style or component has is the template's to refuse. Every loop
//! eats a word and nesting has a limit, so any text ends in bounded time, stack and memory.

use std::sync::Arc;

use gg_core::math;
use gg_diag::Code;

use crate::ast::{
    Assign, Block, BlockKind, Bound, Component, Datum, DatumValue, File, Flag, For, Format, If,
    Item, Node, Op, Operand, OperandWhat, Param, Part, Said, Sample, Style, StyleBody, Unit, What,
    Word,
};
use crate::codes;
use crate::diag::{Diags, Span, Text, brief};
use crate::elsewhere;
use crate::lex::{self, Lexeme, Tok};
use crate::node::{Kind, States};
use crate::template;
use crate::value::Prop;

/// A file's or a theme's most bytes.
pub(crate) const MOST_BYTES: usize = 1 << 20;

/// How deep braces nest in a file.
const MOST_DEPTH: u32 = 64;

/// A name's most bytes.
const MOST_NAME: usize = 64;

/// Parses `source`. What it can't read it reports and leaves out.
pub(crate) fn parse(source: Text, diags: &mut Diags) -> File {
    let mut file = File {
        source: source.clone(),
        uses: Vec::new(),
        data: Vec::new(),
        props: Vec::new(),
        styles: Vec::new(),
        components: Vec::new(),
        items: Vec::new(),
    };
    if too_big(&source, diags) {
        return file;
    }
    let lexemes = lex::lex(&source, diags);
    let first = lexemes.iter().find(|lexeme| lexeme.tok != Tok::Line);
    if let Some(open) = first.filter(|first| first.tok == Tok::OpenParen) {
        let message = "this is the old UI format, RON. A `.ui` file is written in the engine's \
                       own language now, such as `button play \"PLAY\"`; gg-ui's docs hold all \
                       of it (`cargo doc -p gg-ui --open`)";
        diags.add(&source, open.span, codes::UI_OLD_FORMAT, message);
        return file;
    }
    let mut parser = Parser::new(&source, lexemes, diags);
    let mut body = Body::default();
    parser.statements(Holder::File, &mut body, Some(&mut file));
    file.props = body.props;
    file.items = body.items;
    file
}

/// Parses `source` as a theme: its tokens, as written.
pub(crate) fn parse_theme(source: &Text, diags: &mut Diags) -> Vec<Assign> {
    let mut tokens = Vec::new();
    if too_big(source, diags) {
        return tokens;
    }
    let lexemes = lex::lex(source, diags);
    let mut parser = Parser::new(source, lexemes, diags);
    loop {
        parser.skip_ends();
        match parser.tok() {
            Tok::End => return tokens,
            Tok::Word if parser.peek(1).tok == Tok::Colon => {
                tokens.push(parser.assign(true));
                parser.end_statement();
            }
            _ => {
                let message = format!(
                    "a theme holds only tokens, such as `color.accent: #f2b23a`, not {}. Styles \
                     and components go in a `.ui` file",
                    parser.here()
                );
                parser.refuse(codes::UI_SYNTAX, message);
                parser.bump();
                parser.recover();
            }
        }
    }
}

fn too_big(source: &Text, diags: &mut Diags) -> bool {
    let big = source.text.len() > MOST_BYTES;
    if big {
        let message = "the file is over 1 MiB: split it, and bring the parts in with `use`";
        diags.add(source, Span::default(), codes::UI_TOO_BIG, message);
    }
    big
}

/// What braces held.
#[derive(Default)]
struct Body {
    props: Vec<Assign>,
    flags: Vec<Flag>,
    spreads: Vec<Word>,
    items: Vec<Item>,
}

/// Whose statements are parsed, which says what they may be.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Holder {
    File,
    Node,
    Instance,
    Component,
    /// The braces of a `for`, an `if` or an `else`.
    Branch,
}

struct Parser<'a> {
    source: &'a Text,
    lexemes: Vec<Lexeme>,
    at: usize,
    diags: &'a mut Diags,
    depth: u32,
    /// The first brace whose closing one stands at another indentation: likely the one left open,
    /// if the file ends with one open.
    suspect: Option<Span>,
    unclosed: bool,
}

impl<'a> Parser<'a> {
    fn new(source: &'a Text, lexemes: Vec<Lexeme>, diags: &'a mut Diags) -> Self {
        Self {
            source,
            lexemes,
            at: 0,
            diags,
            depth: 0,
            suspect: None,
            unclosed: false,
        }
    }

    /// The word `ahead` of the one parsed next, or the file's end.
    fn peek(&self, ahead: usize) -> Lexeme {
        let last = self.lexemes.len() - 1;
        self.lexemes[(self.at + ahead).min(last)]
    }

    fn tok(&self) -> Tok {
        self.peek(0).tok
    }

    fn span(&self) -> Span {
        self.peek(0).span
    }

    fn slice(&self, span: Span) -> &'a str {
        self.source.slice(span)
    }

    fn bump(&mut self) -> Lexeme {
        let lexeme = self.peek(0);
        self.at = (self.at + 1).min(self.lexemes.len() - 1);
        lexeme
    }

    fn eat(&mut self, tok: Tok) -> bool {
        let found = self.tok() == tok;
        if found {
            self.bump();
        }
        found
    }

    fn is_word(&self, word: &str) -> bool {
        self.tok() == Tok::Word && self.slice(self.span()) == word
    }

    /// Whether the next word follows the one before it with no space between.
    fn joined(&self) -> bool {
        self.at > 0 && self.lexemes[self.at - 1].span.end == self.span().start
    }

    /// The next word as a message says it.
    fn here(&self) -> String {
        match self.tok() {
            Tok::Line => "the line's end".to_owned(),
            Tok::End => "the file's end".to_owned(),
            _ => format!("`{}`", brief(self.slice(self.span()))),
        }
    }

    fn refuse(&mut self, code: Code, message: impl Into<String>) {
        self.refuse_at(self.span(), code, message);
    }

    fn refuse_at(&mut self, span: Span, code: Code, message: impl Into<String>) {
        self.diags.add(self.source, span, code, message);
    }

    /// Passes what's left of a statement that can't be read, up to its end or its holder's.
    fn recover(&mut self) {
        loop {
            match self.tok() {
                Tok::Line | Tok::Semi | Tok::CloseBrace | Tok::End => return,
                Tok::OpenBrace => self.skip_block(),
                _ => {
                    self.bump();
                }
            }
        }
    }

    /// Passes a block whole, from its `{`.
    fn skip_block(&mut self) {
        let mut open = 0_u32;
        loop {
            match self.bump().tok {
                Tok::OpenBrace => open += 1,
                Tok::CloseBrace if open <= 1 => return,
                Tok::CloseBrace => open -= 1,
                Tok::End => return,
                _ => {}
            }
        }
    }

    fn skip_lines(&mut self) {
        while self.eat(Tok::Line) {}
    }

    fn skip_ends(&mut self) {
        while matches!(self.tok(), Tok::Line | Tok::Semi) {
            self.bump();
        }
    }

    /// Checks that a statement ended. One whose braces closed needs no more.
    fn end_statement(&mut self) {
        let closed = self.at > 0 && self.lexemes[self.at - 1].tok == Tok::CloseBrace;
        match self.tok() {
            Tok::Line | Tok::Semi | Tok::CloseBrace | Tok::End => {}
            Tok::Comma => {
                self.refuse(
                    codes::UI_SYNTAX,
                    "a statement ends at a new line or `;`, not `,`",
                );
                self.bump();
            }
            Tok::Word | Tok::Spread if closed => {}
            Tok::Word => {
                let message = format!("a new line or `;` goes before {}", self.here());
                self.refuse(codes::UI_SYNTAX, message);
            }
            _ => {
                let message = format!("a new line or `;` goes here, not {}", self.here());
                self.refuse(codes::UI_SYNTAX, message);
                self.recover();
            }
        }
    }

    /// Eats the `{` that opens a block and parses what's in it, up to its `}`.
    ///
    /// Passes the block whole if it's nested too deep.
    fn block(&mut self, parse: impl FnOnce(&mut Self)) {
        let open = self.span();
        if self.depth == MOST_DEPTH {
            let message =
                format!("braces nest {MOST_DEPTH} deep at most: move what's here into a component");
            self.refuse(codes::UI_TOO_BIG, message);
            self.skip_block();
            return;
        }
        self.bump();
        self.depth += 1;
        parse(self);
        self.depth -= 1;
        if self.tok() == Tok::CloseBrace {
            self.match_indent(open);
            self.bump();
        } else if !self.unclosed {
            self.unclosed = true;
            let open = self.suspect.unwrap_or(open);
            self.refuse_at(open, codes::UI_SYNTAX, "this `{` isn't closed by a `}`");
        }
    }

    /// Notes the brace at `open` if the `}` here starts its line at another indentation.
    fn match_indent(&mut self, open: Span) {
        let starts_line = self.at > 0 && self.lexemes[self.at - 1].tok == Tok::Line;
        if self.suspect.is_some() || !starts_line {
            return;
        }
        let indent = |span: Span| {
            let before = &self.source.text[..span.start as usize];
            let line = &before[before.rfind('\n').map_or(0, |at| at + 1)..];
            line.len() - line.trim_start().len()
        };
        if indent(self.span()) != indent(open) {
            self.suspect = Some(open);
        }
    }

    /// Parses the block that should open here, its `{` maybe on a line of its own, which it
    /// reports. `after` says what the braces belong to. False, reported, if none opens.
    fn must_block(&mut self, after: &str, parse: impl FnOnce(&mut Self)) -> bool {
        let opens = self.own_line_brace() || self.tok() == Tok::OpenBrace;
        if opens {
            self.block(parse);
        } else {
            let message = format!("a `{{` goes here, after {after}, not {}", self.here());
            self.refuse(codes::UI_SYNTAX, message);
            self.recover();
        }
        opens
    }

    /// Moves to a `{` that starts a later line, and reports it.
    fn own_line_brace(&mut self) -> bool {
        let mut ahead = 0;
        while self.peek(ahead).tok == Tok::Line {
            ahead += 1;
        }
        let found = ahead > 0 && self.peek(ahead).tok == Tok::OpenBrace;
        if found {
            self.at += ahead;
            self.refuse(codes::UI_SYNTAX, "a `{` goes on the line of what it opens");
        }
        found
    }

    /// Eats a word that names something, and checks it: `what` says what it names.
    fn name(&mut self, what: &str, dots: bool) -> Word {
        let lexeme = self.bump();
        let text = self.slice(lexeme.span);
        let plain =
            |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-') || (dots && c == '.');
        let start = |c: char| c.is_ascii_alphabetic() || c == '_';
        if text.len() > MOST_NAME {
            let message = format!("{what} is named by at most {MOST_NAME} bytes");
            self.refuse_at(lexeme.span, codes::UI_BAD_NAME, message);
        } else if !text.starts_with(start) || !text.chars().all(plain) || text.ends_with('.') {
            let dotted = if dots { ", `-` and `.`" } else { " and `-`" };
            let message = format!(
                "`{}` can't name {what}: a name starts with a letter and holds ASCII letters, \
                 digits, `_`{dotted}",
                brief(text)
            );
            self.refuse_at(lexeme.span, codes::UI_BAD_NAME, message);
        }
        Word {
            text: text.into(),
            span: lexeme.span,
        }
    }

    /// Parses statements up to the holder's `}` or the file's end, into `body`. A file's styles,
    /// components, data and uses go into `file`.
    fn statements(&mut self, holder: Holder, body: &mut Body, mut file: Option<&mut File>) {
        loop {
            self.skip_ends();
            match self.tok() {
                Tok::End => return,
                Tok::CloseBrace if holder != Holder::File => return,
                Tok::CloseBrace => {
                    self.refuse(codes::UI_SYNTAX, "this `}` closes nothing");
                    self.bump();
                    continue;
                }
                Tok::Spread => self.spread(holder, body),
                Tok::Word if self.peek(1).tok == Tok::Colon => {
                    let name = self.span();
                    let assign = self.assign(false);
                    if matches!(holder, Holder::Component | Holder::Branch) {
                        let message = format!(
                            "`{}` goes on a node: these braces hold only nodes",
                            brief(self.slice(name))
                        );
                        self.refuse_at(name, codes::UI_SYNTAX, message);
                    } else {
                        body.props.push(assign);
                    }
                }
                Tok::Word => {
                    let word = self.slice(self.span());
                    let next = self.peek(1).tok;
                    let top = match word {
                        "use" => next == Tok::Said,
                        "style" | "component" => next == Tok::Word,
                        "data" => next == Tok::OpenBrace,
                        _ => false,
                    };
                    match (&mut file, top) {
                        (Some(file), true) => self.top(word, file),
                        (None, true) => {
                            let message = format!("`{word}` goes outside every node");
                            self.refuse(codes::UI_SYNTAX, message);
                            self.recover();
                        }
                        (_, false) => self.item(holder, body),
                    }
                }
                _ => {
                    // `@import "a.css"`.
                    let word = elsewhere::statement(self.slice(self.peek(1).span));
                    let message = match word.filter(|_| self.tok() == Tok::At) {
                        Some(hint) => hint.to_owned(),
                        None => format!(
                            "a statement starts with a kind, a component or a property's name, \
                             not {}",
                            self.here()
                        ),
                    };
                    self.refuse(codes::UI_SYNTAX, message);
                    self.bump();
                    self.recover();
                }
            }
            self.end_statement();
        }
    }

    fn spread(&mut self, holder: Holder, body: &mut Body) {
        let start = self.bump().span;
        if self.tok() != Tok::Word || !self.joined() {
            self.refuse_at(
                start,
                codes::UI_SYNTAX,
                "`..` is followed by a `for`'s item, such as `..row`",
            );
            self.recover();
            return;
        }
        let item = self.name("an item", false);
        if holder == Holder::Instance {
            body.spreads.push(item);
        } else {
            let message = "`..` passes an item's fields to a component, so it goes in one's braces";
            self.refuse_at(start.to(item.span), codes::UI_SYNTAX, message);
        }
    }

    /// A statement only a file holds, by its keyword, which is next.
    fn top(&mut self, word: &str, file: &mut File) {
        self.bump();
        match word {
            "use" => {
                let span = self.span();
                let said = self.said();
                let mut path = String::new();
                for piece in &said {
                    match piece {
                        Said::Text(text) => path.push_str(text),
                        Said::Read(..) => {
                            let message = "a `use` names its file outright, with no braces";
                            self.refuse_at(span, codes::UI_SYNTAX, message);
                            return;
                        }
                    }
                }
                file.uses.push(Word {
                    text: path.into(),
                    span,
                });
            }
            "data" => self.block(|parser| parser.data(&mut file.data)),
            "style" => {
                if let Some(style) = self.style() {
                    file.styles.push(style);
                }
            }
            _ => {
                if let Some(component) = self.component() {
                    file.components.push(component);
                }
            }
        }
    }

    fn data(&mut self, into: &mut Vec<Datum>) {
        loop {
            self.skip_ends();
            match self.tok() {
                Tok::End | Tok::CloseBrace => return,
                Tok::Word if self.peek(1).tok == Tok::Colon => {
                    let name = self.name("data", false);
                    self.bump();
                    let empty = self.is_word("empty") && self.peek(1).tok == Tok::OpenBracket;
                    if empty {
                        self.bump();
                    } else if self.is_word("empty") && self.peek(1).tok == Tok::OpenBrace {
                        let message =
                            "a list's items are in brackets: `slots: empty [ { key: 1 } ]`";
                        self.refuse(codes::UI_SYNTAX, message);
                        self.recover();
                        continue;
                    }
                    let value = if self.tok() == Tok::OpenBracket {
                        DatumValue::List(self.samples(), empty)
                    } else {
                        DatumValue::One(self.value(false).unwrap_or_default())
                    };
                    into.push(Datum { name, value });
                }
                _ => {
                    let message = format!(
                        "`data` holds names with their defaults, such as `gold: 0`, not {}",
                        self.here()
                    );
                    self.refuse(codes::UI_SYNTAX, message);
                    self.bump();
                    self.recover();
                }
            }
            self.end_statement();
        }
    }

    /// A list's sample items, from its `[`.
    fn samples(&mut self) -> Vec<Sample> {
        let open = self.bump().span;
        let mut samples = Vec::new();
        loop {
            match self.tok() {
                Tok::Line | Tok::Comma | Tok::Semi => {
                    self.bump();
                }
                Tok::CloseBracket => {
                    self.bump();
                    return samples;
                }
                Tok::OpenBrace => {
                    let span = self.span();
                    let mut fields = Vec::new();
                    self.block(|parser| parser.fields(&mut fields));
                    samples.push(Sample { span, fields });
                }
                Tok::End | Tok::CloseBrace => {
                    self.refuse_at(open, codes::UI_SYNTAX, "this `[` isn't closed by a `]`");
                    return samples;
                }
                _ => {
                    let message = format!(
                        "a list holds items, such as `{{ key: 1, count: 3 }}`, not {}",
                        self.here()
                    );
                    self.refuse(codes::UI_SYNTAX, message);
                    while !matches!(
                        self.tok(),
                        Tok::OpenBrace
                            | Tok::CloseBrace
                            | Tok::CloseBracket
                            | Tok::Comma
                            | Tok::Line
                            | Tok::End
                    ) {
                        self.bump();
                    }
                }
            }
        }
    }

    /// A sample item's fields, up to its `}`.
    fn fields(&mut self, into: &mut Vec<Assign>) {
        loop {
            while matches!(self.tok(), Tok::Line | Tok::Comma | Tok::Semi) {
                self.bump();
            }
            match self.tok() {
                Tok::End | Tok::CloseBrace => return,
                Tok::Word if self.peek(1).tok == Tok::Colon => {
                    let name = self.name("a field", false);
                    self.bump();
                    let value = self.value(false).unwrap_or_default();
                    into.push(Assign { name, value });
                }
                _ => {
                    let message = format!(
                        "an item holds fields, such as `count: 3`, not {}",
                        self.here()
                    );
                    self.refuse(codes::UI_SYNTAX, message);
                    self.bump();
                    self.recover();
                }
            }
        }
    }

    fn style(&mut self) -> Option<Style> {
        let name = self.name("a style", true);
        let mut parent = None;
        if self.eat(Tok::Colon) {
            if self.tok() != Tok::Word {
                let message = format!("a style's name goes here, after `:`, not {}", self.here());
                self.refuse(codes::UI_SYNTAX, message);
                self.recover();
                return None;
            }
            parent = Some(self.name("a style", true));
        } else if self.tok() == Tok::Word && self.peek(1).tok == Tok::Word {
            let message = format!(
                "a style extends another by a `:`: `style {}: {} {{ … }}`",
                brief(&name.text),
                brief(self.slice(self.peek(1).span))
            );
            self.refuse(codes::UI_SYNTAX, message);
            self.bump();
            parent = Some(self.name("a style", true));
        }
        let mut body = StyleBody::default();
        self.must_block("the style's name", |parser| {
            parser.style_body(true, &mut body);
        });
        Some(Style { name, parent, body })
    }

    /// A style's or a block's statements, up to its `}`. `blocks` says whether it may hold blocks.
    fn style_body(&mut self, blocks: bool, into: &mut StyleBody) {
        loop {
            self.skip_ends();
            match self.tok() {
                Tok::End | Tok::CloseBrace => return,
                Tok::Word if self.peek(1).tok == Tok::Colon && !self.colon_block() => {
                    let assign = self.assign(false);
                    into.props.push(assign);
                }
                Tok::Word => {
                    let word = self.slice(self.span());
                    let kind = match word {
                        "enter" => BlockKind::Enter,
                        "leave" => BlockKind::Leave,
                        "loop" => BlockKind::Loop,
                        "pulse" => BlockKind::Pulse,
                        "part" => BlockKind::Part,
                        _ => BlockKind::State,
                    };
                    if kind == BlockKind::State {
                        if let Some((words, colon)) = self.state_block_words() {
                            if let Some(colon) = colon {
                                let header = self.slice(self.span().to(self.peek(words - 1).span));
                                let message =
                                    format!("a block has no `:`: `{} {{ … }}`", brief(header));
                                self.refuse_at(colon.span, codes::UI_SYNTAX, message);
                            }
                            if !blocks {
                                let message = format!(
                                    "a block holds only properties: `{}` goes beside it, in the \
                                     style",
                                    brief(word)
                                );
                                self.refuse(codes::UI_SYNTAX, message);
                            }
                            let name = self.name("a block", false);
                            let mut more = Vec::new();
                            for _ in 1..words {
                                more.push(self.name("a block", false));
                            }
                            if colon.is_some() {
                                self.bump();
                            }
                            let mut body = StyleBody::default();
                            let read = self.must_block("the block's name", |parser| {
                                parser.style_body(false, &mut body);
                            });
                            if read {
                                into.blocks.push(Block {
                                    kind,
                                    name,
                                    more,
                                    body,
                                });
                            }
                        } else {
                            let message = if known(word) {
                                format!("a property has a `:` after its name: `{word}: …`")
                            } else {
                                format!(
                                    "a style holds properties, such as `gap: 8`, and blocks, such \
                                     as `focus {{ … }}`, not `{}`",
                                    brief(word)
                                )
                            };
                            self.refuse(codes::UI_SYNTAX, message);
                            self.bump();
                            self.recover();
                        }
                    } else {
                        // Read on as the block it's meant as.
                        let colon = Some(self.peek(1)).filter(|next| next.tok == Tok::Colon);
                        if let Some(colon) = colon {
                            let message = format!("a block has no `:`: `{} {{ … }}`", brief(word));
                            self.refuse_at(colon.span, codes::UI_SYNTAX, message);
                        }
                        let next = self.peek(1 + usize::from(colon.is_some())).tok;
                        let named = matches!(kind, BlockKind::Pulse | BlockKind::Part);
                        if next != if named { Tok::Word } else { Tok::OpenBrace } {
                            let message = match kind {
                                BlockKind::Pulse => {
                                    "a pulse names its event: `pulse press { … }`, or `change`, \
                                     `focus` or `deny`"
                                        .to_owned()
                                }
                                BlockKind::Part => "a part is named: `part knob { … }`".to_owned(),
                                _ => format!(
                                    "a style holds properties, such as `gap: 8`, and blocks, such \
                                     as `focus {{ … }}`, not `{}`",
                                    brief(word)
                                ),
                            };
                            self.refuse(codes::UI_SYNTAX, message);
                            self.bump();
                            self.recover();
                        } else {
                            if !blocks {
                                let message = format!(
                                    "a block holds only properties: `{}` goes beside it, in the \
                                     style",
                                    brief(word)
                                );
                                self.refuse(codes::UI_SYNTAX, message);
                            }
                            if named {
                                self.bump();
                            }
                            let name = self.name("a block", false);
                            if colon.is_some() {
                                self.bump();
                            } else if self.tok() == Tok::Colon {
                                let state = self.slice(self.peek(1).span);
                                let state = if state == "{" { "focus" } else { state };
                                let message = format!(
                                    "a block has no `:`, and a state of it goes in its braces: \
                                     `{word} {} {{ {} {{ … }} }}`",
                                    brief(&name.text),
                                    brief(state)
                                );
                                self.refuse(codes::UI_SYNTAX, message);
                                self.recover();
                                continue;
                            }
                            let mut body = StyleBody::default();
                            let read = self.must_block("the block's name", |parser| {
                                parser.style_body(kind == BlockKind::Part, &mut body);
                            });
                            if read {
                                into.blocks.push(Block {
                                    kind,
                                    name,
                                    more: Vec::new(),
                                    body,
                                });
                            }
                        }
                    }
                }
                _ => {
                    let message = format!(
                        "a style holds properties, such as `gap: 8`, and blocks, such as \
                         `focus {{ … }}`, not {}",
                        self.here()
                    );
                    self.refuse(codes::UI_SYNTAX, message);
                    self.bump();
                    self.recover();
                }
            }
            self.end_statement();
        }
    }

    /// Whether the word that's next, with a `:` after it, opens a block: `hover: { … }`.
    fn colon_block(&self) -> bool {
        let word = self.slice(self.span());
        let named = BLOCKS.contains(&word) || States::named(word).is_some();
        // A flag's: what's in it is no binding.
        let holds = match self.peek(3).tok {
            Tok::Line => true,
            Tok::CloseBrace => Prop::named(word).is_none(),
            Tok::Word => {
                matches!(self.peek(4).tok, Tok::Colon | Tok::OpenBrace | Tok::Word)
                    && Prop::named(word).is_none()
            }
            _ => false,
        };
        self.peek(2).tok == Tok::OpenBrace && (named || holds)
    }

    /// Counts 1+ consecutive `Tok::Word`s opening a state block before `{` (or `: {`).
    fn state_block_words(&self) -> Option<(usize, Option<Lexeme>)> {
        let mut count = 0;
        while self.peek(count).tok == Tok::Word {
            count += 1;
        }
        if count == 0 {
            return None;
        }
        match self.peek(count).tok {
            Tok::OpenBrace => Some((count, None)),
            Tok::Colon if self.peek(count + 1).tok == Tok::OpenBrace => {
                Some((count, Some(self.peek(count))))
            }
            _ => None,
        }
    }

    fn component(&mut self) -> Option<Component> {
        let name = self.name("a component", false);
        if !capital(&name.text) {
            let message = format!(
                "a component's name starts with a capital, which tells it from a kind, unlike `{}`",
                brief(&name.text)
            );
            self.refuse_at(name.span, codes::UI_BAD_NAME, message);
        }
        let mut params = Vec::new();
        if self.eat(Tok::OpenParen) {
            if !self.params(&mut params) {
                return None;
            }
        } else {
            let message = format!(
                "parentheses go here, with or without parameters: `component {}() {{ … }}`",
                brief(&name.text)
            );
            self.refuse(codes::UI_SYNTAX, message);
        }
        let mut body = Body::default();
        self.must_block("the component's parameters", |parser| {
            parser.statements(Holder::Component, &mut body, None);
        });
        Some(Component {
            name,
            params,
            items: body.items,
        })
    }

    /// A component's parameters, up to and with the `)`. False if they can't be read on from.
    fn params(&mut self, into: &mut Vec<Param>) -> bool {
        loop {
            self.skip_lines();
            match self.tok() {
                Tok::CloseParen => {
                    self.bump();
                    return true;
                }
                Tok::Word => {
                    let name = self.name("a parameter", false);
                    let mut default = Vec::new();
                    if self.tok() == Tok::Colon {
                        let message = "a parameter's default follows `=`: `text = \"\"`";
                        self.refuse(codes::UI_SYNTAX, message);
                        self.bump();
                        default = self.value(false).unwrap_or_default();
                    } else if self.eat(Tok::Equals) {
                        default = self.value(false).unwrap_or_default();
                    }
                    into.push(Param { name, default });
                    self.skip_lines();
                    if self.tok() != Tok::CloseParen && !self.eat(Tok::Comma) {
                        let message =
                            format!("a `,` or `)` goes after a parameter, not {}", self.here());
                        self.refuse(codes::UI_SYNTAX, message);
                        self.recover();
                        return false;
                    }
                }
                _ => {
                    let message = format!("a parameter's name goes here, not {}", self.here());
                    self.refuse(codes::UI_SYNTAX, message);
                    self.recover();
                    return false;
                }
            }
        }
    }

    /// A node, a `for`, an `if`, a `slot` or a `flag`, whose first word is next.
    fn item(&mut self, holder: Holder, body: &mut Body) {
        let word = self.slice(self.span());
        let next = self.peek(1).tok;
        match word {
            "for" if next == Tok::Word => body.items.extend(self.each()),
            "if" => {
                let mut items = Vec::new();
                self.branches(&mut items);
                body.items.append(&mut items);
            }
            "else" => {
                let message = "this `else` follows no `if`: it goes after the `}` of one";
                self.refuse(codes::UI_SYNTAX, message);
                self.bump();
                self.recover();
            }
            "slot" if matches!(next, Tok::Line | Tok::Semi | Tok::CloseBrace | Tok::End) => {
                let span = self.bump().span;
                body.items.push(Item::Slot(span));
            }
            "flag" if next == Tok::Word => self.flag(holder, body),
            _ => body.items.extend(self.node()),
        }
    }

    fn flag(&mut self, holder: Holder, body: &mut Body) {
        let start = self.bump().span;
        let name = self.name("a flag", false);
        if !self.eat(Tok::Colon) {
            let message = format!(
                "a flag has a test: `flag {}: {{health < 0.25}}`",
                brief(&name.text)
            );
            self.refuse_at(name.span, codes::UI_SYNTAX, message);
            self.recover();
            return;
        }
        let Some(value) = self.value(false) else {
            return;
        };
        if holder == Holder::Node {
            body.flags.push(Flag { name, value });
        } else {
            let message = "a flag goes in a node's braces: it's a state of that node";
            self.refuse_at(start.to(name.span), codes::UI_SYNTAX, message);
        }
    }

    fn each(&mut self) -> Option<Item> {
        let span = self.bump().span;
        let item = self.name("an item", false);
        let braced = self.is_word("in") && self.peek(1).tok == Tok::OpenBrace;
        if !self.is_word("in") || self.peek(1).tok != Tok::Word {
            let message = match braced {
                true => "a `for` names its list without braces: `for slot in slots { … }`",
                false => "a `for` is written `for slot in slots { … }`",
            };
            self.refuse(codes::UI_SYNTAX, message);
            if braced {
                self.bump();
                self.skip_block();
            }
            self.recover();
            return None;
        }
        self.bump();
        let list = self.name("a list", false);
        let mut body = Body::default();
        self.must_block("the list's name", |parser| {
            parser.statements(Holder::Branch, &mut body, None);
        });
        Some(Item::For(For {
            span,
            item,
            list,
            items: body.items,
        }))
    }

    /// An `if` and its `else`. An `else if` is an `if` in the `else`, so each nests a level.
    fn branches(&mut self, into: &mut Vec<Item>) {
        let start = self.bump().span;
        let braced = self.eat(Tok::OpenBrace);
        let test = self.bound();
        if braced {
            let message = "an `if` takes its test without braces: `if shape == \"toggle\" { … }`";
            self.refuse_at(start, codes::UI_SYNTAX, message);
            self.close_bound();
        }
        let Some((bound, span)) = test else {
            self.recover();
            return;
        };
        let mut then = Body::default();
        self.must_block("the test", |parser| {
            parser.statements(Holder::Branch, &mut then, None);
        });
        let mut other = Body::default();
        let mut ahead = 0;
        while self.peek(ahead).tok == Tok::Line {
            ahead += 1;
        }
        let follows = self.peek(ahead);
        if follows.tok == Tok::Word && self.slice(follows.span) == "else" {
            self.at += ahead + 1;
            if !self.is_word("if") {
                self.must_block("`else`", |parser| {
                    parser.statements(Holder::Branch, &mut other, None);
                });
            } else if self.depth == MOST_DEPTH {
                let message = format!("`else if`s nest {MOST_DEPTH} deep at most");
                self.refuse(codes::UI_TOO_BIG, message);
                self.recover();
            } else {
                self.depth += 1;
                self.branches(&mut other.items);
                self.depth -= 1;
            }
        }
        into.push(Item::If(If {
            test: Part {
                span,
                what: What::Bound(bound, 1.0),
            },
            then: then.items,
            other: other.items,
        }));
    }

    fn node(&mut self) -> Option<Item> {
        let lexeme = self.bump();
        let word = self.slice(lexeme.span);
        let kind = Word {
            text: word.into(),
            span: lexeme.span,
        };
        let component = capital(word);
        if !component && Kind::named(word).is_none() {
            let opens = self.tok() == Tok::OpenBrace;
            let keyword = match word {
                "use" => "`use` names a file: `use \"ui/common.ui\"`",
                "data" => "`data` opens braces: `data { gold: 0 }`",
                "style" => "`style` is followed by its name: `style card { … }`",
                "component" => "`component` is followed by its name: `component Card() { … }`",
                "flag" => "a flag is named and tested: `flag low: {health < 0.25}`",
                "for" => "a `for` is written `for slot in slots { … }`",
                "slot" => "a `slot` stands alone: it's where a component's children go",
                word => elsewhere::statement(word).unwrap_or_default(),
            };
            if !keyword.is_empty() {
                self.refuse_at(kind.span, codes::UI_SYNTAX, keyword);
                self.recover();
                return None;
            }
            let block = States::named(word).is_some() || BLOCKS.contains(&word);
            if opens && block || word == "pulse" || word == "part" {
                let whole = match word {
                    "pulse" => "pulse press",
                    "part" => "part knob",
                    word => word,
                };
                let message = format!(
                    "`{word}` goes in a style, not on a node: `style card {{ {whole} {{ … }} }}`, \
                     and `style: card` on it"
                );
                self.refuse_at(kind.span, codes::UI_BAD_PROPERTY, message);
                self.recover();
                return None;
            }
            if !opens && known(word) {
                let value = if FLAGS.contains(&word) { "true" } else { "…" };
                let message = format!("a property has a `:` after its name: `{word}: {value}`");
                self.refuse_at(kind.span, codes::UI_SYNTAX, message);
                self.recover();
                return None;
            }
        }
        let mut name = None;
        if self.tok() == Tok::Word {
            if self.peek(1).tok == Tok::Colon {
                let message = format!(
                    "a node's properties go in braces: `{} {{ {}: … }}`",
                    brief(word),
                    brief(self.slice(self.span()))
                );
                self.refuse(codes::UI_SYNTAX, message);
                self.recover();
                return None;
            }
            name = Some(self.name("a node", false));
        }
        if let Some(message) = self.unsaid(word, name.as_ref()) {
            self.refuse(codes::UI_SYNTAX, message);
            self.recover();
            return None;
        }
        let mut room = None;
        if matches!(self.tok(), Tok::Number | Tok::Token) {
            if word == "spacer" {
                room = self.part();
            } else {
                let message = format!(
                    "{} can't follow {}: a node's name starts with a letter, and its sizes go in \
                     its braces",
                    self.here(),
                    brief(word)
                );
                self.refuse(codes::UI_BAD_NAME, message);
                self.bump();
            }
        }
        let mut text = None;
        if self.tok() == Tok::Said {
            let span = self.span();
            let said = self.said();
            text = Some(Part {
                span,
                what: What::Said(said),
            });
        }
        let mut body = Body::default();
        if self.own_line_brace() || self.tok() == Tok::OpenBrace {
            let holder = if component {
                Holder::Instance
            } else {
                Holder::Node
            };
            self.block(|parser| parser.statements(holder, &mut body, None));
        }
        Some(Item::Node(Box::new(Node {
            kind,
            name,
            text,
            room,
            props: body.props,
            flags: body.flags,
            spreads: body.spreads,
            items: body.items,
        })))
    }

    /// What's wrong with how a node of kind or component `word` is given its string or its values,
    /// if what's next is how other languages do it: `Card("a")`, `text {gold}`, `text $gold`.
    fn unsaid(&self, word: &str, name: Option<&Word>) -> Option<String> {
        let next = self.peek(1);
        let inside = self.slice(next.span);
        let called = match name {
            Some(name) => format!("{word} {}", name.text),
            None => word.to_owned(),
        };
        let says = Kind::named(word).is_some_and(|kind| kind == Kind::Text || kind.is_control());
        match self.tok() {
            Tok::OpenParen if capital(word) => Some(format!(
                "an instance's values go in braces, each by its parameter's name: `{} {{ title: \
                 {} }}`",
                brief(&called),
                if next.tok == Tok::Said {
                    brief(inside)
                } else {
                    "\"…\"".to_owned()
                }
            )),
            Tok::OpenParen => {
                let message = "a node has no parentheses: its string follows its name, such as \
                               `button play \"PLAY\"`";
                Some(message.to_owned())
            }
            // A lone name in braces that's no node.
            Tok::OpenBrace
                if says
                    && next.tok == Tok::Word
                    && self.peek(2).tok == Tok::CloseBrace
                    && !(capital(inside) || inside == "slot" || known(inside))
                    && Kind::named(inside).is_none() =>
            {
                Some(format!(
                    "a string shows data: `{} \"{{{}}}\"`",
                    brief(&called),
                    brief(inside)
                ))
            }
            Tok::Token if says => Some(format!(
                "a `$` reads the theme, and a string shows data: `{} \"{{{}}}\"`",
                brief(&called),
                brief(&self.slice(self.span())[1..])
            )),
            _ => None,
        }
    }

    /// `name: value`, whose name is next. `token` says that it names a theme's token.
    fn assign(&mut self, token: bool) -> Assign {
        let name = if token {
            self.name("a token", true)
        } else {
            // A property no kind has is refused with a suggestion, once its node is known.
            let span = self.bump().span;
            Word {
                text: self.slice(span).into(),
                span,
            }
        };
        self.bump();
        let value = self.value(token).unwrap_or_default();
        Assign { name, value }
    }

    /// A value's parts, up to the statement's end. `None`, reported, if it has none or one can't
    /// be read.
    fn value(&mut self, theme: bool) -> Option<Vec<Part>> {
        let mut parts = Vec::new();
        loop {
            match self.tok() {
                Tok::Line | Tok::Semi | Tok::Comma | Tok::CloseBrace | Tok::End => break,
                Tok::CloseParen => break,
                // `width: 24 height: 30`: the statement's end is missing. `gg:move` is an asset.
                Tok::Word if self.peek(1).tok == Tok::Colon && !parts.is_empty() => {
                    let word = self.slice(self.span());
                    if known(word) || self.peek(1).span.end != self.peek(2).span.start {
                        break;
                    }
                }
                _ => {}
            }
            let opens = self.tok() == Tok::OpenBrace;
            if opens && theme {
                let message = "a theme reads no data: its values are the same for every UI";
                self.refuse(codes::UI_BAD_VALUE, message);
                self.recover();
                return None;
            }
            match self.part() {
                Some(part) => parts.push(part),
                None => {
                    self.recover();
                    return None;
                }
            }
        }
        if parts.is_empty() {
            let message = format!("a value goes here, not {}", self.here());
            self.refuse(codes::UI_SYNTAX, message);
            return None;
        }
        Some(parts)
    }

    /// The next part of a value, or `None` if what's next isn't one, reported.
    fn part(&mut self) -> Option<Part> {
        let lexeme = self.peek(0);
        let mut span = lexeme.span;
        let what = match lexeme.tok {
            Tok::Number => {
                self.bump();
                let (number, unit) = self.number(span)?;
                let percent = self.tok() == Tok::Percent && self.joined();
                if percent {
                    span = span.to(self.bump().span);
                }
                if percent && unit == Unit::Em {
                    let message = "a number is in ems or percent, not both";
                    self.refuse_at(span, codes::UI_BAD_VALUE, message);
                    return None;
                }
                What::Number(number, if percent { Unit::Percent } else { unit })
            }
            Tok::Word => {
                self.bump();
                if self.tok() == Tok::OpenParen && self.joined() {
                    self.refuse_at(
                        span,
                        codes::UI_SYNTAX,
                        elsewhere::function(self.slice(span)),
                    );
                    return None;
                }
                // A sound or a node named with a colon: `gg:move`, `entry:quit`.
                while self.tok() == Tok::Colon
                    && self.joined()
                    && matches!(self.peek(1).tok, Tok::Word | Tok::Number)
                    && self.peek(1).span.start == self.span().end
                {
                    self.bump();
                    span = span.to(self.bump().span);
                }
                What::Word(self.slice(span).into())
            }
            Tok::Said => What::Said(self.said()),
            Tok::Hex => {
                self.bump();
                let Some(color) = math::hex(self.slice(span)) else {
                    let message = format!(
                        "`{}` isn't a color, which is `#rgb`, `#rrggbb` or `#rrggbbaa`. A comment \
                         starts with `//`",
                        brief(self.slice(span))
                    );
                    self.refuse_at(span, codes::UI_BAD_VALUE, message);
                    return None;
                };
                let alpha = self.alpha(&mut span)?;
                What::Color(color.with_w(color.w * alpha))
            }
            Tok::Token => {
                self.bump();
                let name = &self.slice(span)[1..];
                if name.is_empty() {
                    let message = "a `$` is followed by a token's name: `$color.accent`";
                    self.refuse_at(span, codes::UI_SYNTAX, message);
                    return None;
                }
                let alpha = self.alpha(&mut span)?;
                What::Token(name.into(), alpha)
            }
            Tok::OpenBrace => {
                self.bump();
                let bound = self.bound();
                if let Some((bound, _)) = &bound
                    && self.tok() != Tok::CloseBrace
                {
                    self.trailing(bound);
                }
                let close = self.close_bound();
                let ((bound, _), close) = bound.zip(close)?;
                span = span.to(close);
                let alpha = self.alpha(&mut span)?;
                What::Bound(bound, alpha)
            }
            Tok::OpenBracket => {
                self.bump();
                let mut parts = Vec::new();
                loop {
                    match self.tok() {
                        Tok::Line | Tok::Comma => {
                            self.bump();
                        }
                        Tok::CloseBracket => break,
                        Tok::Said => {
                            let span = self.span();
                            let what = What::Said(self.said());
                            parts.push(Part { span, what });
                        }
                        _ => {
                            let message = format!(
                                "a list here holds strings: `[\"Low\", \"High\"]`, not {}",
                                self.here()
                            );
                            self.refuse(codes::UI_SYNTAX, message);
                            return None;
                        }
                    }
                }
                span = span.to(self.bump().span);
                What::List(parts)
            }
            _ => {
                let message = match self.slice(span) {
                    "@" => "an `@` follows a color with no space: `$color.text@0.6`".to_owned(),
                    "+" | "*" | "/" | "-" | "(" => {
                        "a value has no arithmetic: code computes, and a token names a result"
                            .to_owned()
                    }
                    _ => format!("a value goes here, not {}", self.here()),
                };
                self.refuse(codes::UI_SYNTAX, message);
                return None;
            }
        };
        Some(Part { span, what })
    }

    /// What an `@` right here multiplies alpha by, or 1 without one. Grows `span` over it.
    fn alpha(&mut self, span: &mut Span) -> Option<f32> {
        if self.tok() != Tok::At || !self.joined() {
            return Some(1.0);
        }
        self.bump();
        let given = self.span();
        let alpha = match self.tok() {
            Tok::Number if self.joined() => {
                self.bump();
                self.number(given)
            }
            _ => None,
        };
        match alpha {
            Some((alpha, Unit::Canvas)) if (0.0..=1.0).contains(&alpha) => {
                *span = span.to(given);
                Some(alpha as f32)
            }
            _ => {
                let message = "an `@` is followed by an alpha from 0 to 1: `$color.text@0.6`";
                self.refuse_at(given, codes::UI_BAD_VALUE, message);
                None
            }
        }
    }

    /// The number at `span` and its unit, or `None`, reported.
    fn number(&mut self, span: Span) -> Option<(f64, Unit)> {
        let text = self.slice(span);
        let digits = |c: char| c.is_ascii_digit() || c == '.';
        let start = usize::from(text.starts_with('-'));
        let end = text[start..]
            .find(|c| !digits(c))
            .map_or(text.len(), |at| at + start);
        let (number, unit) = text.split_at(end);
        let parsed = number.parse::<f64>().ok().filter(|n| n.abs() <= 1e15);
        let message = match (parsed, unit) {
            (Some(number), "") => return Some((number, Unit::Canvas)),
            (Some(number), "em") => return Some((number, Unit::Em)),
            (Some(_), "s") => format!("`{text}`: a time is in seconds, written as `{number}`"),
            (Some(ms), "ms") => format!(
                "`{text}`: a time is in seconds, written as `{}`",
                ms / 1000.0
            ),
            (Some(_), "px" | "pt" | "rem") => format!(
                "`{text}`: a length is in canvas units, 1,080 to the view's height, written as \
                 `{number}`"
            ),
            _ => format!(
                "`{}` isn't a number, such as `24`, `-0.5`, `2.4em` or `62%`. An asset's ID goes \
                 in quotes",
                brief(text)
            ),
        };
        self.refuse_at(span, codes::UI_BAD_VALUE, message);
        None
    }

    /// A name, `!` of one, or a test, up to the brace after it, and its place.
    fn bound(&mut self) -> Option<(Bound, Span)> {
        let start = self.span();
        let not = self.eat(Tok::Not);
        let left = self.operand()?;
        let mut span = start.to(left.span);
        if !matches!(left.what, OperandWhat::Name(_)) {
            let message = "a test starts with a name that `data` declares: `{gold > 10}`";
            self.refuse_at(left.span, codes::UI_SYNTAX, message);
            return None;
        }
        let op = match self.tok() {
            Tok::Is => Op::Is,
            Tok::IsNot => Op::IsNot,
            Tok::Less => Op::Less,
            Tok::LessOrIs => Op::LessOrIs,
            Tok::More => Op::More,
            Tok::MoreOrIs => Op::MoreOrIs,
            Tok::Equals => {
                self.refuse(codes::UI_SYNTAX, "a test for the same value is `==`");
                Op::Is
            }
            _ => {
                let test = None;
                return Some((Bound { not, left, test }, span));
            }
        };
        self.bump();
        let right = self.operand()?;
        span = span.to(right.span);
        if not {
            let message = "`!` goes before a lone name: use `!=`, `<` or `>` to test otherwise";
            self.refuse_at(start, codes::UI_SYNTAX, message);
        }
        let test = Some((op, right));
        Some((
            Bound {
                not: false,
                left,
                test,
            },
            span,
        ))
    }

    fn operand(&mut self) -> Option<Operand> {
        let span = self.span();
        let what = match self.tok() {
            Tok::Word => {
                self.bump();
                match self.slice(span) {
                    "true" => OperandWhat::Flag(true),
                    "false" => OperandWhat::Flag(false),
                    name => OperandWhat::Name(name.into()),
                }
            }
            Tok::Number => {
                self.bump();
                match self.number(span)? {
                    (number, Unit::Canvas) => OperandWhat::Number(number),
                    _ => {
                        let message = "a test compares plain numbers, with no unit";
                        self.refuse_at(span, codes::UI_BAD_VALUE, message);
                        return None;
                    }
                }
            }
            Tok::Said => {
                let said = self.said();
                let mut text = String::new();
                for piece in &said {
                    match piece {
                        Said::Text(piece) => text.push_str(piece),
                        Said::Read(..) => {
                            let message = "a test's text reads nothing: compare two names instead";
                            self.refuse_at(span, codes::UI_SYNTAX, message);
                            return None;
                        }
                    }
                }
                OperandWhat::Text(text.into())
            }
            Tok::Hex => {
                self.bump();
                match math::hex(self.slice(span)) {
                    Some(color) => OperandWhat::Color(color),
                    None => {
                        let message = "a color is `#rgb`, `#rrggbb` or `#rrggbbaa`";
                        self.refuse_at(span, codes::UI_BAD_VALUE, message);
                        return None;
                    }
                }
            }
            _ => {
                let message = format!(
                    "a binding is a name or one test of it, such as `{{gold}}`, `{{!over}}` or \
                     `{{gold > 10}}`, so a name or a value goes here, not {}",
                    self.here()
                );
                self.refuse(codes::UI_SYNTAX, message);
                return None;
            }
        };
        Some(Operand { span, what })
    }

    /// Passes what's left of a binding, its `}` too, so a fault in it doesn't close its node. The
    /// brace's place, if it came next.
    fn close_bound(&mut self) -> Option<Span> {
        let whole = self.tok() == Tok::CloseBrace;
        while !matches!(
            self.tok(),
            Tok::CloseBrace | Tok::OpenBrace | Tok::Line | Tok::Semi | Tok::End
        ) {
            self.bump();
        }
        let close = self.span();
        (self.eat(Tok::CloseBrace) && whole).then_some(close)
    }

    /// Reports what follows `bound` in its braces.
    fn trailing(&mut self, bound: &Bound) {
        let message = match self.slice(self.span()) {
            "?" => {
                let name = match &bound.left.what {
                    OperandWhat::Name(name) if !name.contains('.') => name,
                    _ => "low",
                };
                format!(
                    "a binding doesn't choose between values: give the node a flag, `flag {name}: \
                     {{…}}`, and its style a block, `{name} {{ … }}`. `if` and `else` choose \
                     between nodes"
                )
            }
            ":" => "a format goes in a string: `\"{volume:%}\"`".to_owned(),
            "&" | "|" | "and" | "or" | "==" | "!=" | "<" | ">" => {
                "a binding is one test: have code set a flag that says the rest, or nest an `if`"
                    .to_owned()
            }
            "+" | "*" | "/" | "-" | "%" => {
                "a binding has no arithmetic: have code set the result".to_owned()
            }
            _ => format!("a `}}` goes here, after the binding, not {}", self.here()),
        };
        self.refuse(codes::UI_SYNTAX, message);
    }

    /// The string that's next, as the text and the names it's made of. Reports what it can't read
    /// and leaves it out.
    fn said(&mut self) -> Vec<Said> {
        let span = self.bump().span;
        let quoted = self.slice(span);
        let quote = &quoted[..1];
        let inside = &quoted[1..];
        let inside = inside.strip_suffix(quote).unwrap_or(inside);
        let start = span.start as usize + 1;
        let place = |from: usize, to: usize| Span::new(start + from..start + to);
        let mut said = Vec::new();
        let mut text = String::new();
        let mut at = 0;
        while let Some(c) = inside[at..].chars().next() {
            let rest = &inside[at + c.len_utf8()..];
            match c {
                '\\' => {
                    let escaped = rest.chars().next();
                    match escaped {
                        Some('n') => text.push('\n'),
                        Some(c @ ('"' | '\\' | '\'')) => text.push(c),
                        _ => {
                            let len = 1 + escaped.map_or(0, char::len_utf8);
                            let message = "a string escapes only `\\n`, `\\\"` and `\\\\`: write \
                                           any other character as itself";
                            self.refuse_at(place(at, at + len), codes::UI_SYNTAX, message);
                        }
                    }
                    at += 1 + escaped.map_or(0, char::len_utf8);
                }
                '{' | '}' if rest.starts_with(c) => {
                    text.push(c);
                    at += 2;
                }
                '{' => {
                    let Some(len) = rest.find('}') else {
                        let message = "this `{` isn't closed by a `}`. Write `{{` for a brace";
                        self.refuse_at(place(at, at + 1), codes::UI_SYNTAX, message);
                        break;
                    };
                    if !text.is_empty() {
                        said.push(Said::Text(std::mem::take(&mut text).into()));
                    }
                    said.extend(self.read(&rest[..len], start + at + 1));
                    at += len + 2;
                }
                c => {
                    text.push(c);
                    at += c.len_utf8();
                }
            }
        }
        if !text.is_empty() || said.is_empty() {
            said.push(Said::Text(text.into()));
        }
        said
    }

    /// What `inside` a string's braces reads, from byte `start` of the file.
    fn read(&mut self, inside: &str, start: usize) -> Option<Said> {
        let (name, format) = match inside.split_once(':') {
            Some((name, format)) => (name, Some(format)),
            None => (inside, None),
        };
        let lead = name.len() - name.trim_start().len();
        let trimmed = name.trim();
        let whole = Span::new(start..start + inside.len());
        let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.');
        if trimmed.is_empty() || !trimmed.chars().all(plain) {
            let message = "a string's braces hold a name that `data` declares, maybe with a \
                           format: `{gold}`, `{volume:%}`. Use `if` or `show` for a test, and \
                           `{{` for a brace";
            self.refuse_at(whole, codes::UI_SYNTAX, message);
            return None;
        }
        let span = Span::new(start + lead..start + lead + trimmed.len());
        let format = match format.map(str::trim) {
            None => Format::Plain,
            Some("%") => Format::Percent,
            Some("time") => Format::Time,
            Some("upper") => Format::Upper,
            Some("lower") => Format::Lower,
            Some(given) => {
                let decimals = given.strip_prefix('.').and_then(|n| n.parse::<u8>().ok());
                let Some(decimals) = decimals.filter(|&decimals| decimals <= 9) else {
                    let at = start + name.len() + 1;
                    let message = format!(
                        "`{}` isn't a format: `%` (0.5 as 50%), `.1` (one decimal), `time` \
                         (02:05), `upper` or `lower`",
                        brief(given)
                    );
                    let span = Span::new(at..start + inside.len());
                    self.refuse_at(span, codes::UI_BAD_VALUE, message);
                    return None;
                };
                Format::Decimals(decimals)
            }
        };
        let text: Arc<str> = trimmed.into();
        Some(Said::Read(Word { text, span }, format))
    }
}

/// The blocks of a style that stand alone and aren't a state's.
const BLOCKS: [&str; 3] = ["enter", "leave", "loop"];

/// The properties that are `true` or `false`.
const FLAGS: [&str; 9] = [
    "show",
    "disabled",
    "selected",
    "on",
    "wrap",
    "clip",
    "mask",
    "keep_room",
    "wasd",
];

/// Whether `word` starts with a capital, as a component's name does.
pub(crate) fn capital(word: &str) -> bool {
    word.starts_with(|c: char| c.is_ascii_uppercase())
}

/// Whether some node or style takes a property of this name.
fn known(word: &str) -> bool {
    Prop::named(word).is_some() || template::behaves(word) || word.starts_with("transition")
}
