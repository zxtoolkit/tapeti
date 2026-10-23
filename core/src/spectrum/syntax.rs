// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 AJ Banck
// Portions Copyleft (C) 1997-2001 ThunderWare Research Center, written by Martijn van der Heide
// (Taper, tpbasic.c, GPL-2.0-or-later)

//! Does a tokenised line say something a Spectrum would accept?
//!
//! [`tokenise_line`](super::source::tokenise_line) turns text into bytes without checking
//! what they mean, so `10 PRINT AND` comes out as a program line. This is the second half.
//! Statements follow TAPER's `tpbasic.c`: a walk against the 48K ROM's syntax tables (the
//! command classes at 1A48 in "The Complete Spectrum ROM Disassembly"). Every keyword has a
//! `Kind` and a list of what must follow it: a *class* (one of the ROM's fifteen operand
//! shapes) or a literal byte (`(`, `,`, `TO`). [`check_line`] walks statement by statement
//! against those lists. Expressions are read as the ROM's SCANNING reads them, by its
//! operator priorities, and variables, subscripts and slices as LOOK-VARS, STK-VAR and
//! SLICING take them; where TAPER and the ROM part, the ROM decides.
//!
//! Only the 48K ROM is known: Interface 1, Microdrive and disc syntax (CAT, FORMAT, MOVE,
//! ERASE, OPEN #, CLOSE #, `LOAD *`, `SAVE !`) is taken as read rather than guessed at,
//! since a false positive blocks a real edit. PLAY is checked only as a list of strings,
//! not against what the 128K ROM allows after it.
//!
//! Deliberate departures from TAPER's own checker:
//! - TAPER's `TokenBracket` is global, so it lets a nested expression run past an operator
//!   and rejects `LET a$=a$( TO LEN a$-1)` (the standard way to drop a string's last
//!   character); here every operator binds by the ROM's priority.
//! - `DEF FN a()=1` (no arguments) is accepted; TAPER reports it as an empty parameter list
//!   even though the Spectrum allows it.
//! - A statement may start with `:` (`IF a THEN : PRINT 1`); TAPER reports that as ending
//!   where it should not.
//! - No comma list or PRINT item loop spins on an operand that consumes nothing, which is
//!   what `DATA 1)` and `PRINT !` do to TAPER's classes 13 and 5.
//! - Running off the end of the line reads ENTER rather than whatever lies behind it; both
//!   count brackets first, but TAPER's pointer leaves the buffer if one is still unclosed.

use super::charset::token_name;
use super::source::number_len;

/// What a byte is when a statement or an expression runs into it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    /// A character, an operator, or a word like THEN that its command handles:
    /// nothing of its own to check.
    Plain,
    /// A command, which only stands at the start of a statement.
    Command,
    /// INK to OVER: a command, and an item PRINT and PLOT take.
    Colour,
    /// A function giving a number.
    Number,
    /// A function giving a string.
    Text,
    /// AT and TAB, which only PRINT, LPRINT and INPUT take.
    Item,
}

/// The type of an expression. The ROM keeps the same one bit.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Ty {
    Num,
    Str,
}

// The ROM's operand classes, as TAPER numbers them. Twelve and up are not the
// ROM's: they stand for the shapes its class 5 and 6 routines special-case.
const VAR: u8 = 1; // the variable LET assigns to
const ASSIGN: u8 = 2; // what LET assigns, of the variable's own type
const OPT_NUM: u8 = 3; // a number, or nothing at all
const LETTER: u8 = 4; // a one letter numeric variable
const ITEMS: u8 = 5; // the items of PRINT, LPRINT and INPUT
const NUM: u8 = 6; // a number
const COLOUR: u8 = 7; // a colour item's value, which is a number
const NUM2: u8 = 8; // two numbers with a comma between
const PLOT: u8 = 9; // colour items, then two numbers
const STR: u8 = 10; // a string
const TAPE: u8 = 11; // LOAD, SAVE and the rest of the cassette commands
const STRINGS: u8 = 12; // strings with commas between
const EXPRS: u8 = 13; // expressions with commas between
const VARS: u8 = 14; // variables with commas between
const DEFFN: u8 = 15; // DEF FN's name, its parameters and its body
const DIMS: u8 = 16; // DIM's array and its sizes
const LISTING: u8 = 17; // LIST's stream and line number

const END: u8 = 0x0d;
const MARK: u8 = 0x0e; // five bytes of a number no digits stand for, stripped down to the marker
const INKEY: u8 = 0xa6;
const FN: u8 = 0xa8;
const SCREEN: u8 = 0xaa;
const CODE: u8 = 0xaf;
const USR: u8 = 0xc0;
const NOT: u8 = 0xc3;
const BIN: u8 = 0xc4;
const OR: u8 = 0xc5;
const AND: u8 = 0xc6;
const LINE: u8 = 0xca;
const THEN: u8 = 0xcb;
const TO: u8 = 0xcc;
const STEP: u8 = 0xcd;
const MERGE: u8 = 0xd5;
const VERIFY: u8 = 0xd6;
const DATA: u8 = 0xe4;
const REM: u8 = 0xea;
const FOR: u8 = 0xeb;
const INPUT: u8 = 0xee;
const LOAD: u8 = 0xef;
const SAVE: u8 = 0xf8;
const IF: u8 = 0xfa;
const DRAW: u8 = 0xfc;

/// Every token from SPECTRUM (0xa3) to COPY (0xff): what it is, and what has to
/// follow it. A byte of 32 or more in the operand list is that byte itself.
const TOKEN_SYNTAX: [(Kind, &[u8]); 93] = [
    (Kind::Command, &[]),                                      // SPECTRUM
    (Kind::Command, &[STRINGS]),                               // PLAY
    (Kind::Number, &[]),                                       // RND
    (Kind::Text, &[]),                                         // INKEY$
    (Kind::Number, &[]),                                       // PI
    (Kind::Number, &[]),                                       // FN, whose type is its name's
    (Kind::Number, &[b'(', NUM2, b')']),                       // POINT
    (Kind::Text, &[b'(', NUM2, b')']),                         // SCREEN$
    (Kind::Number, &[b'(', NUM2, b')']),                       // ATTR
    (Kind::Item, &[NUM2]),                                     // AT
    (Kind::Item, &[NUM]),                                      // TAB
    (Kind::Text, &[STR]),                                      // VAL$
    (Kind::Number, &[STR]),                                    // CODE
    (Kind::Number, &[STR]),                                    // VAL
    (Kind::Number, &[STR]),                                    // LEN
    (Kind::Number, &[NUM]),                                    // SIN
    (Kind::Number, &[NUM]),                                    // COS
    (Kind::Number, &[NUM]),                                    // TAN
    (Kind::Number, &[NUM]),                                    // ASN
    (Kind::Number, &[NUM]),                                    // ACS
    (Kind::Number, &[NUM]),                                    // ATN
    (Kind::Number, &[NUM]),                                    // LN
    (Kind::Number, &[NUM]),                                    // EXP
    (Kind::Number, &[NUM]),                                    // INT
    (Kind::Number, &[NUM]),                                    // SQR
    (Kind::Number, &[NUM]),                                    // SGN
    (Kind::Number, &[NUM]),                                    // ABS
    (Kind::Number, &[NUM]),                                    // PEEK
    (Kind::Number, &[NUM]),                                    // IN
    (Kind::Number, &[NUM]),                                    // USR
    (Kind::Text, &[NUM]),                                      // STR$
    (Kind::Text, &[NUM]),                                      // CHR$
    (Kind::Number, &[NUM]),                                    // NOT
    (Kind::Number, &[]),                                       // BIN
    (Kind::Plain, &[]),                                        // OR
    (Kind::Plain, &[]),                                        // AND
    (Kind::Plain, &[]),                                        // <=
    (Kind::Plain, &[]),                                        // >=
    (Kind::Plain, &[]),                                        // <>
    (Kind::Plain, &[]),                                        // LINE
    (Kind::Plain, &[]),                                        // THEN
    (Kind::Plain, &[]),                                        // TO
    (Kind::Plain, &[]),                                        // STEP
    (Kind::Command, &[DEFFN]),                                 // DEF FN
    (Kind::Command, &[TAPE]),                                  // CAT
    (Kind::Command, &[TAPE]),                                  // FORMAT
    (Kind::Command, &[TAPE]),                                  // MOVE
    (Kind::Command, &[TAPE]),                                  // ERASE
    (Kind::Command, &[TAPE]),                                  // OPEN #
    (Kind::Command, &[TAPE]),                                  // CLOSE #
    (Kind::Command, &[TAPE]),                                  // MERGE
    (Kind::Command, &[TAPE]),                                  // VERIFY
    (Kind::Command, &[NUM2]),                                  // BEEP
    (Kind::Command, &[PLOT, b',', NUM]),                       // CIRCLE
    (Kind::Colour, &[COLOUR]),                                 // INK
    (Kind::Colour, &[COLOUR]),                                 // PAPER
    (Kind::Colour, &[COLOUR]),                                 // FLASH
    (Kind::Colour, &[COLOUR]),                                 // BRIGHT
    (Kind::Colour, &[COLOUR]),                                 // INVERSE
    (Kind::Colour, &[COLOUR]),                                 // OVER
    (Kind::Command, &[NUM2]),                                  // OUT
    (Kind::Command, &[ITEMS]),                                 // LPRINT
    (Kind::Command, &[LISTING]),                               // LLIST
    (Kind::Command, &[]),                                      // STOP
    (Kind::Command, &[VARS]),                                  // READ
    (Kind::Command, &[EXPRS]),                                 // DATA
    (Kind::Command, &[OPT_NUM]),                               // RESTORE
    (Kind::Command, &[]),                                      // NEW
    (Kind::Command, &[NUM]),                                   // BORDER
    (Kind::Command, &[]),                                      // CONTINUE
    (Kind::Command, &[DIMS]),                                  // DIM
    (Kind::Command, &[ITEMS]),                                 // REM
    (Kind::Command, &[LETTER, b'=', NUM, TO, NUM, STEP, NUM]), // FOR
    (Kind::Command, &[NUM]),                                   // GO TO
    (Kind::Command, &[NUM]),                                   // GO SUB
    (Kind::Command, &[ITEMS]),                                 // INPUT
    (Kind::Command, &[TAPE]),                                  // LOAD
    (Kind::Command, &[LISTING]),                               // LIST
    (Kind::Command, &[VAR, b'=', ASSIGN]),                     // LET
    (Kind::Command, &[NUM]),                                   // PAUSE
    (Kind::Command, &[LETTER]),                                // NEXT
    (Kind::Command, &[NUM2]),                                  // POKE
    (Kind::Command, &[ITEMS]),                                 // PRINT
    (Kind::Command, &[PLOT]),                                  // PLOT
    (Kind::Command, &[OPT_NUM]),                               // RUN
    (Kind::Command, &[TAPE]),                                  // SAVE
    (Kind::Command, &[OPT_NUM]),                               // RANDOMIZE
    (Kind::Command, &[NUM, THEN]),                             // IF
    (Kind::Command, &[]),                                      // CLS
    (Kind::Command, &[PLOT, b',', NUM]),                       // DRAW
    (Kind::Command, &[OPT_NUM]),                               // CLEAR
    (Kind::Command, &[]),                                      // RETURN
    (Kind::Command, &[]),                                      // COPY
];

/// How deep brackets and operators may nest before we call it nonsense. A line
/// can be 64K of `(`, and the walk below is recursive.
const MAX_DEPTH: u32 = 48;

/// The body of one program line: everything after the four byte header, up to
/// and including the ENTER. `Ok` means the Spectrum would take it.
pub fn check_line(body: &[u8], basic128: bool) -> Result<(), String> {
    let s = strip(body);
    brackets_match(&s)?;
    let mut c = Check { s, at: 0, statement: 0, basic128, depth: 0, let_ty: Ty::Num };
    match c.line() {
        Ok(()) => Ok(()),
        Err(message) if c.statement > 1 => Err(format!("statement {}: {message}", c.statement)),
        Err(message) => Err(message),
    }
}

/// The line with everything the syntax does not read taken out: spaces, colour
/// controls and their operands, and the five bytes behind a number. Strings keep
/// their bytes, so what is inside one cannot end a statement, and REM takes the
/// rest of the line with it.
fn strip(body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(body.len());
    let mut in_string = false;
    let mut p = 0;
    while p < body.len() {
        let c = body[p];
        p += 1;
        if in_string {
            if c == END {
                break;
            }
            out.push(c);
            in_string = c != b'"';
            continue;
        }
        match c {
            END => break,
            b'"' => {
                in_string = true;
                out.push(c);
            }
            REM => {
                out.push(c);
                break;
            }
            MARK => {
                // The Spectrum lists no number's five bytes, so its syntax never meets
                // them: not behind digits, a DEF FN parameter or a name. Only five bytes
                // where an operand goes, with no digits in front, stand for the number.
                let behind = out.last().is_some_and(|b| b.is_ascii_alphanumeric() || b"$.)\"".contains(b));
                if !behind {
                    out.push(c);
                }
                p = (p + 5).min(body.len());
            }
            0x10..=0x15 => p += 1,
            0x16 | 0x17 => p += 2,
            0x00..=0x20 => {}
            _ => out.push(c),
        }
    }
    out.push(END);
    out
}

/// Counted over the whole line before anything else, as TAPER does it: the walk
/// below reads a bracket as the end of what opened it, and would run off the end
/// of a line that closes one too few.
fn brackets_match(s: &[u8]) -> Result<(), String> {
    let mut open = 0i32;
    let mut in_string = false;
    for &c in s {
        match c {
            b'"' => in_string = !in_string,
            b'(' if !in_string => open += 1,
            b')' if !in_string => {
                open -= 1;
                if open < 0 {
                    return Err("a bracket is closed that was never opened".to_string());
                }
            }
            _ => {}
        }
    }
    if open > 0 {
        return Err("a bracket is left open".to_string());
    }
    Ok(())
}

struct Check {
    s: Vec<u8>,
    at: usize,
    statement: u32,
    basic128: bool,
    depth: u32,
    /// The type of the variable LET is assigning, for its class 2.
    let_ty: Ty,
}

impl Check {
    fn peek(&self) -> u8 {
        self.s.get(self.at).copied().unwrap_or(END)
    }

    fn kind(&self, c: u8) -> Kind {
        self.syntax(c).0
    }

    fn syntax(&self, c: u8) -> (Kind, &'static [u8]) {
        if c < 0xa3 || (c < 0xa5 && !self.basic128) {
            return (Kind::Plain, &[]);
        }
        TOKEN_SYNTAX[usize::from(c) - 0xa3]
    }

    /// What to call a byte in a message.
    fn name(&self, c: u8) -> String {
        match c {
            END => "the end of the line".to_string(),
            b':' => "the end of the statement".to_string(),
            MARK => "a number".to_string(),
            _ => match token_name(c, self.basic128) {
                Some(name) => format!("\"{name}\""),
                None if (0x20..0x7f).contains(&c) => format!("\"{}\"", char::from(c)),
                None => format!("the byte {c:02X}"),
            },
        }
    }

    fn at_end(&self) -> bool {
        matches!(self.peek(), b':' | END)
    }

    /// An operand has to start here, not stop.
    fn want_more(&self) -> Result<(), String> {
        if self.at_end() {
            return Err("the statement stops short".to_string());
        }
        Ok(())
    }

    fn need(&mut self, byte: u8) -> Result<(), String> {
        if self.peek() != byte {
            return Err(format!("expected {}, but got {}", self.name(byte), self.name(self.peek())));
        }
        self.at += 1;
        Ok(())
    }

    /// Everything up to the next statement, taken as read.
    fn skip_statement(&mut self) {
        let mut in_string = false;
        while self.at < self.s.len() {
            let c = self.s[self.at];
            if c == b'"' {
                in_string = !in_string;
            } else if !in_string && (c == b':' || c == END) {
                return;
            }
            self.at += 1;
        }
    }

    // ---- statements --------------------------------------------------------

    fn line(&mut self) -> Result<(), String> {
        while self.peek() != END {
            // An empty statement is legal, if unusual: "IF a THEN : PRINT 1".
            if self.peek() == b':' {
                self.at += 1;
                continue;
            }
            self.statement += 1;
            let keyword = self.peek();
            self.at += 1;
            if keyword == REM {
                return Ok(());
            }
            let (kind, classes) = self.syntax(keyword);
            if kind != Kind::Command && kind != Kind::Colour {
                return Err(format!("{} does not start a statement", self.name(keyword)));
            }
            for &class in classes {
                // FOR needs no STEP, and DRAW no third value.
                let optional = (keyword == FOR && class == STEP) || (keyword == DRAW && class == b',');
                if self.peek() == END && !matches!(class, OPT_NUM | ITEMS | LISTING) {
                    if optional {
                        break;
                    }
                    return Err("the statement stops short".to_string());
                }
                if class >= 32 {
                    if self.peek() != class {
                        if self.peek() == b':' && optional {
                            break;
                        }
                        return Err(format!(
                            "expected {}, but got {}",
                            self.name(class),
                            self.name(self.peek())
                        ));
                    }
                    self.at += 1;
                } else {
                    self.class(class, keyword)?;
                }
            }
            // What follows THEN is the next statement, not the end of this one.
            if keyword != IF && !self.at_end() {
                return Err(format!("{} is not where a statement ends", self.name(self.peek())));
            }
        }
        Ok(())
    }

    // ---- the operand classes ----------------------------------------------

    fn class(&mut self, class: u8, keyword: u8) -> Result<(), String> {
        match class {
            VAR => {
                self.let_ty = self.a_variable()?;
                Ok(())
            }
            ASSIGN => {
                let want = self.let_ty;
                if self.value(None)? != want {
                    Err(match want {
                        Ty::Num => "a number variable takes a number".to_string(),
                        Ty::Str => "a string variable takes a string".to_string(),
                    })
                } else {
                    Ok(())
                }
            }
            OPT_NUM => {
                if self.at_end() {
                    return Ok(());
                }
                self.class(NUM, keyword)
            }
            LETTER => self.letter(keyword),
            ITEMS if keyword == INPUT => self.input_items(),
            ITEMS => self.print_items(keyword),
            NUM | COLOUR => {
                self.value(Some(Ty::Num))?;
                Ok(())
            }
            NUM2 => {
                self.class(NUM, keyword)?;
                self.need(b',')?;
                self.class(NUM, keyword)
            }
            PLOT => {
                // Each colour item ends in a comma or a semicolon, either will do.
                while self.kind(self.peek()) == Kind::Colour {
                    self.at += 1;
                    self.class(COLOUR, keyword)?;
                    self.want_more()?;
                    if !matches!(self.peek(), b',' | b';') {
                        return Err(format!("expected \";\", but got {}", self.name(self.peek())));
                    }
                    self.at += 1;
                }
                self.want_more()?;
                self.class(NUM2, keyword)
            }
            STR => {
                self.value(Some(Ty::Str))?;
                Ok(())
            }
            TAPE => self.tape(keyword),
            STRINGS | EXPRS => self.list(class, keyword),
            VARS => self.variables(),
            DEFFN => self.def_fn(),
            DIMS => self.dims(),
            LISTING => self.listing(),
            _ => Ok(()),
        }
    }

    /// An expression that has to be there, and to be of the type asked for.
    fn value(&mut self, want: Option<Ty>) -> Result<Ty, String> {
        self.want_more()?;
        let ty = self.expression()?;
        match want {
            Some(w) if w != ty => Err(match w {
                Ty::Num => "expected a number, and this is a string".to_string(),
                Ty::Str => "expected a string, and this is a number".to_string(),
            }),
            _ => Ok(ty),
        }
    }

    /// Class 4: the one letter numeric variable FOR and NEXT count with.
    fn letter(&mut self, keyword: u8) -> Result<(), String> {
        if !self.peek().is_ascii_alphabetic() {
            return Err(format!("{} is not a variable", self.name(self.peek())));
        }
        self.at += 1;
        match self.peek() {
            c if c.is_ascii_alphanumeric() || c == b'$' => {
                Err(format!("{} counts with a one letter number", self.name(keyword)))
            }
            b'(' => Err(format!("{} counts with a one letter number, not an array", self.name(keyword))),
            _ => Ok(()),
        }
    }

    /// PRINT's items (PRINT-2 at 1FDF), which INPUT's brackets hold as well: any
    /// number of them, each but the last followed by a `;`, `,` or `'`.
    fn print_items(&mut self, keyword: u8) -> Result<(), String> {
        loop {
            while matches!(self.peek(), b';' | b',' | b'\'') {
                self.at += 1;
            }
            if self.at_end() || self.peek() == b')' {
                return Ok(());
            }
            self.print_item(keyword)?;
            if !matches!(self.peek(), b';' | b',' | b'\'') {
                return Ok(());
            }
        }
    }

    /// One item (PR-ITEM-1 at 1FFC): AT, TAB, a colour item, a stream, or a value
    /// of either type.
    fn print_item(&mut self, keyword: u8) -> Result<(), String> {
        let c = self.peek();
        if matches!(self.kind(c), Kind::Item | Kind::Colour) || c == b'#' {
            self.at += 1;
            let class = if c == b'#' { NUM } else { self.syntax(c).1[0] };
            return self.class(class, keyword);
        }
        self.value(None)?;
        Ok(())
    }

    /// INPUT's items (IN-ITEM-1 at 20C1): a variable to read into, LINE and a
    /// string variable, PRINT items between brackets, or a PRINT item of its own.
    /// Unlike PRINT, INPUT needs at least one.
    fn input_items(&mut self) -> Result<(), String> {
        loop {
            let mut separated = false;
            while matches!(self.peek(), b';' | b',' | b'\'') {
                self.at += 1;
                separated = true;
            }
            if separated && (self.at_end() || self.peek() == b')') {
                return Ok(());
            }
            let c = self.peek();
            if c == b'(' {
                self.at += 1;
                self.print_items(INPUT)?;
                self.need(b')')?;
            } else if c == LINE {
                self.at += 1;
                self.want_more()?;
                if self.a_variable()? != Ty::Str {
                    return Err("INPUT LINE reads into a string".to_string());
                }
            } else if c.is_ascii_alphabetic() {
                self.a_variable()?;
            } else {
                self.print_item(INPUT)?;
            }
            if !matches!(self.peek(), b';' | b',' | b'\'') {
                return Ok(());
            }
        }
    }

    /// Classes 12 and 13: what PLAY and DATA take, with commas between.
    fn list(&mut self, class: u8, keyword: u8) -> Result<(), String> {
        loop {
            let ty = self.value(None)?;
            if class == STRINGS && ty != Ty::Str {
                return Err(format!("{} takes strings", self.name(keyword)));
            }
            if self.at_end() {
                return Ok(());
            }
            self.need(b',')?;
        }
    }

    /// Class 14: the variables READ reads into.
    fn variables(&mut self) -> Result<(), String> {
        loop {
            self.a_variable()?;
            if self.at_end() {
                return Ok(());
            }
            self.need(b',')?;
        }
    }

    /// Class 15: DEF FN's one letter name, its parameters and a body of the
    /// name's type (1F60). The brackets are needed even with nothing between them.
    fn def_fn(&mut self) -> Result<(), String> {
        let ty = self.fn_name()?;
        self.need(b'(')?;
        if self.peek() == b')' {
            self.at += 1;
        } else {
            loop {
                if !self.peek().is_ascii_alphabetic() {
                    return Err(format!("{} is not a parameter", self.name(self.peek())));
                }
                self.at += 1;
                if self.peek().is_ascii_alphanumeric() {
                    return Err("a parameter has a one letter name".to_string());
                }
                if self.peek() == b'$' {
                    self.at += 1;
                }
                if self.peek() != b',' {
                    break;
                }
                self.at += 1;
            }
            self.need(b')')?;
        }
        self.need(b'=')?;
        if self.value(None)? != ty {
            return Err(match ty {
                Ty::Num => "a number function gives a number".to_string(),
                Ty::Str => "a string function gives a string".to_string(),
            });
        }
        Ok(())
    }

    /// Class 16: DIM's array and its sizes (2C02), which are numbers between
    /// brackets for a string array too.
    fn dims(&mut self) -> Result<(), String> {
        if !self.peek().is_ascii_alphabetic() {
            return Err(format!("{} is not a variable", self.name(self.peek())));
        }
        self.at += 1;
        if self.peek() == b'$' {
            self.at += 1;
        }
        if self.peek().is_ascii_alphanumeric() {
            return Err("an array has a one letter name".to_string());
        }
        self.need(b'(')?;
        self.numbers(true)
    }

    /// Class 17: what LIST and LLIST take (17F5): a stream, a line number, or a
    /// stream and then a line number after a `;` or a `,`.
    fn listing(&mut self) -> Result<(), String> {
        if self.peek() == b'#' {
            self.at += 1;
            self.value(Some(Ty::Num))?;
            if !matches!(self.peek(), b';' | b',') {
                return Ok(());
            }
            self.at += 1;
        } else if self.at_end() {
            return Ok(());
        }
        self.value(Some(Ty::Num))?;
        Ok(())
    }

    /// Class 11. LOAD, SAVE, VERIFY and MERGE off tape are checked; the rest is
    /// Interface 1 and disc syntax this does not know.
    fn tape(&mut self, keyword: u8) -> Result<(), String> {
        if !matches!(keyword, LOAD | SAVE | VERIFY | MERGE) || matches!(self.peek(), b'*' | b'!') {
            self.skip_statement();
            return Ok(());
        }
        // SCREEN$ with a bracket is the name's own first word, as in LOAD SCREEN$ (0,0).
        let screen = self.peek() == SCREEN && self.s.get(self.at + 1) != Some(&b'(');
        if self.at_end() || screen || matches!(self.peek(), CODE | DATA | LINE) {
            return Err(format!("{} wants a name", self.name(keyword)));
        }
        self.class(STR, keyword)?;
        if self.at_end() {
            return Ok(());
        }
        match self.peek() {
            CODE => {
                if keyword == MERGE {
                    return Err("MERGE reads a program, not CODE".to_string());
                }
                self.at += 1;
                if self.at_end() {
                    return Ok(());
                }
                self.class(NUM, keyword)?;
                if self.peek() == b',' {
                    self.at += 1;
                    self.class(NUM, keyword)?;
                } else if !self.at_end() {
                    return Err(format!("expected \",\", but got {}", self.name(self.peek())));
                }
            }
            SCREEN => self.at += 1,
            DATA => {
                self.at += 1;
                self.want_more()?;
                if !self.peek().is_ascii_alphabetic() {
                    return Err(format!("{} is not a variable", self.name(self.peek())));
                }
                self.at += 1;
                if self.peek().is_ascii_alphanumeric() {
                    return Err("an array has a one letter name".to_string());
                }
                if self.peek() == b'$' {
                    self.at += 1;
                }
                self.need(b'(')?;
                self.need(b')')?;
            }
            LINE if keyword == SAVE => {
                self.at += 1;
                self.class(NUM, keyword)?;
            }
            c => return Err(format!("{} is not a kind of file", self.name(c))),
        }
        Ok(())
    }

    // ---- variables ---------------------------------------------------------

    /// A variable that has to be here, with its subscripts and slices (class 1 at
    /// 1C1F): what LET assigns to and READ and INPUT read into.
    fn a_variable(&mut self) -> Result<Ty, String> {
        match self.variable()? {
            Some(ty) => Ok(ty),
            None => Err(format!("{} is not a variable", self.name(self.peek()))),
        }
    }

    /// A variable at the cursor, and what its brackets hold (LOOK-VARS at 28B2,
    /// STK-VAR at 2996). A one letter number with a bracket is an array; a string
    /// with one is an array or a slice, which the ROM cannot tell apart without the
    /// variables, so it takes both; a longer name takes no bracket at all.
    fn variable(&mut self) -> Result<Option<Ty>, String> {
        if !self.peek().is_ascii_alphabetic() {
            return Ok(None);
        }
        self.at += 1;
        match self.peek() {
            b'(' => {
                self.at += 1;
                self.numbers(false)?;
                return Ok(Some(Ty::Num));
            }
            b'$' => {
                self.at += 1;
                if self.peek() == b'(' {
                    self.at += 1;
                    self.string_subscripts()?;
                }
                return Ok(Some(Ty::Str));
            }
            _ => {}
        }
        while self.peek().is_ascii_alphanumeric() {
            self.at += 1;
        }
        match self.peek() {
            b'$' => Err("a string variable has a one letter name".to_string()),
            b'(' => Err("an array has a one letter name".to_string()),
            _ => Ok(Some(Ty::Num)),
        }
    }

    /// A numeric array's subscripts, or DIM's sizes: numbers with commas between,
    /// up to and including the closing bracket.
    fn numbers(&mut self, dim: bool) -> Result<(), String> {
        loop {
            self.index()?;
            match self.peek() {
                b',' => self.at += 1,
                b')' => {
                    self.at += 1;
                    return Ok(());
                }
                TO if dim => return Err("DIM takes sizes, not a slice".to_string()),
                TO => return Err("only a string can be sliced".to_string()),
                c => return Err(format!("expected \")\", but got {}", self.name(c))),
            }
        }
    }

    /// What a string's bracket holds: subscripts with commas between, any of them
    /// left out and the last one perhaps a slice (`c$(i,1 TO 10)`), and then any
    /// number of slices (`a$(i)(2 TO 4)`).
    fn string_subscripts(&mut self) -> Result<(), String> {
        loop {
            match self.peek() {
                b')' => {
                    self.at += 1;
                    break;
                }
                TO => {
                    self.slice_to()?;
                    break;
                }
                _ => {}
            }
            self.index()?;
            match self.peek() {
                b',' => self.at += 1,
                b')' => {
                    self.at += 1;
                    break;
                }
                TO => {
                    self.slice_to()?;
                    break;
                }
                c => return Err(format!("expected \")\", but got {}", self.name(c))),
            }
        }
        while self.peek() == b'(' {
            self.slicing()?;
        }
        Ok(())
    }

    /// A slice of any string (SLICING at 2A52): `(2 TO 4)`, `( TO 4)`, `(2 TO )`,
    /// `(2)`, or `()` for all of it.
    fn slicing(&mut self) -> Result<(), String> {
        self.at += 1;
        match self.peek() {
            b')' => {
                self.at += 1;
                return Ok(());
            }
            TO => return self.slice_to(),
            _ => {}
        }
        self.index()?;
        match self.peek() {
            b')' => {
                self.at += 1;
                Ok(())
            }
            TO => self.slice_to(),
            c => Err(format!("expected \"TO\", but got {}", self.name(c))),
        }
    }

    /// From a slice's TO to its closing bracket, with or without a number between.
    fn slice_to(&mut self) -> Result<(), String> {
        self.at += 1;
        if self.peek() != b')' {
            self.index()?;
        }
        self.need(b')')
    }

    /// One subscript or slice bound, which is a number.
    fn index(&mut self) -> Result<(), String> {
        self.want_more()?;
        if self.expression()? != Ty::Num {
            return Err("an index is a number".to_string());
        }
        Ok(())
    }

    /// A function's one letter name, as FN and DEF FN have it, and its type.
    fn fn_name(&mut self) -> Result<Ty, String> {
        if !self.peek().is_ascii_alphabetic() {
            return Err(format!("{} is not the name of a function", self.name(self.peek())));
        }
        self.at += 1;
        if self.peek().is_ascii_alphanumeric() {
            return Err("a function has a one letter name".to_string());
        }
        if self.peek() == b'$' {
            self.at += 1;
            return Ok(Ty::Str);
        }
        Ok(Ty::Num)
    }

    // ---- expressions -------------------------------------------------------

    /// An expression of either type, as SCANNING (24FB) reads one: operands and
    /// the operators between them, each operator waiting on a stack until one of
    /// no higher priority comes along. The expression ends where no operator
    /// follows an operand, and what comes there is for the caller to judge.
    fn expression(&mut self) -> Result<Ty, String> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err("the line nests deeper than the Spectrum would follow".to_string());
        }
        let ty = self.scan();
        self.depth -= 1;
        ty
    }

    fn scan(&mut self) -> Result<Ty, String> {
        let mut waiting: Vec<Op> = Vec::new();
        loop {
            let mut ty = loop {
                let c = self.peek();
                // A unary plus is passed over, as at S-U-PLUS (25AF).
                if c == b'+' {
                    self.at += 1;
                    continue;
                }
                match self.prefix(c) {
                    Some(op) => {
                        self.at += if c == INKEY { 2 } else { 1 };
                        waiting.push(op);
                    }
                    None => break self.operand()?,
                }
            };
            // A string, and only a string, may be sliced, again and again (S-CONT-2 at 2712).
            while self.peek() == b'(' {
                if ty == Ty::Num {
                    return Err("only a string can be sliced".to_string());
                }
                self.slicing()?;
            }
            let c = self.peek();
            let next = priority(c);
            while let Some(&op) = waiting.last() {
                if op.priority < next.unwrap_or(0) {
                    break;
                }
                waiting.pop();
                ty = self.apply(op, ty)?;
            }
            let Some(priority) = next else {
                return Ok(ty);
            };
            waiting.push(self.binary(c, priority, ty)?);
            self.at += 1;
        }
    }

    /// The operator a prefix at the cursor stands for (S-NEGATE at 26DF): unary
    /// minus, NOT, INKEY$ with a stream, or a function of one operand.
    fn prefix(&self, c: u8) -> Option<Op> {
        let op = |priority, operand, result| Some(Op { priority, operand, result, token: c, binary: false });
        match c {
            b'-' => op(9, Some(Ty::Num), Ty::Num),
            NOT => op(4, Some(Ty::Num), Ty::Num),
            INKEY if self.s.get(self.at + 1) == Some(&b'#') => op(16, Some(Ty::Num), Ty::Str),
            // USR "a" is where a UDG lives, and USR 32768 a machine code routine.
            USR => op(16, None, Ty::Num),
            _ => match self.syntax(c) {
                (kind @ (Kind::Number | Kind::Text), &[class @ (NUM | STR)]) => op(
                    16,
                    Some(if class == NUM { Ty::Num } else { Ty::Str }),
                    if kind == Kind::Number { Ty::Num } else { Ty::Str },
                ),
                _ => None,
            },
        }
    }

    /// A binary operator after an operand of type `left` (S-LOOP at 2773): a string
    /// takes `+`, a comparison, or AND with a number on its right.
    fn binary(&self, c: u8, priority: u8, left: Ty) -> Result<Op, String> {
        let (operand, result) = match left {
            Ty::Num => (Ty::Num, Ty::Num),
            Ty::Str if c == b'+' => (Ty::Str, Ty::Str),
            Ty::Str if Self::equation(c) => (Ty::Str, Ty::Num),
            Ty::Str if c == AND => (Ty::Num, Ty::Str),
            Ty::Str => return Err(format!("{} wants a number on its left", self.name(c))),
        };
        Ok(Op { priority, operand: Some(operand), result, token: c, binary: true })
    }

    /// An operator applied to what was read since it was put on the stack.
    fn apply(&self, op: Op, ty: Ty) -> Result<Ty, String> {
        match op.operand {
            Some(want) if want != ty => Err(if op.token == b'+' || (op.binary && Self::equation(op.token)) {
                "two types meet in one expression".to_string()
            } else if op.binary {
                format!("{} wants a number on its right", self.name(op.token))
            } else if want == Ty::Num {
                "expected a number, and this is a string".to_string()
            } else {
                "expected a string, and this is a number".to_string()
            }),
            _ => Ok(op.result),
        }
    }

    /// One operand (the table at 2596 and S-ALPHNUM at 2684): a string, a bracketed
    /// expression, a number, a variable, or a function that is a value of its own.
    fn operand(&mut self) -> Result<Ty, String> {
        let c = self.peek();
        match c {
            b'"' => {
                // Two in a row put a quote in the string, so read them all.
                while self.peek() == b'"' {
                    self.at += 1;
                    while self.peek() != b'"' {
                        if self.peek() == END {
                            return Err("a string is not closed".to_string());
                        }
                        self.at += 1;
                    }
                    self.at += 1;
                }
                Ok(Ty::Str)
            }
            b'(' => {
                self.at += 1;
                let ty = self.expression()?;
                self.need(b')')?;
                Ok(ty)
            }
            // A number with no digits in front of its five bytes.
            MARK => {
                self.at += 1;
                Ok(Ty::Num)
            }
            BIN => {
                self.at += 1;
                while matches!(self.peek(), b'0' | b'1') {
                    self.at += 1;
                }
                if self.peek() == MARK {
                    self.at += 1;
                }
                Ok(Ty::Num)
            }
            _ if c.is_ascii_digit() || c == b'.' => {
                let digits = number_len(&self.s[self.at..], false);
                if digits == 0 {
                    return Err(format!("{} is not the start of a value", self.name(c)));
                }
                self.at += digits;
                if self.peek() == MARK {
                    self.at += 1;
                }
                Ok(Ty::Num)
            }
            FN => {
                self.at += 1;
                let ty = self.fn_name()?;
                self.need(b'(')?;
                if self.peek() == b')' {
                    self.at += 1;
                    return Ok(ty);
                }
                loop {
                    self.value(None)?;
                    if self.peek() != b',' {
                        break;
                    }
                    self.at += 1;
                }
                self.need(b')')?;
                Ok(ty)
            }
            _ if matches!(self.kind(c), Kind::Number | Kind::Text) => {
                // RND, PI, INKEY$, and the three that bracket two numbers of their own.
                self.at += 1;
                for &class in self.syntax(c).1 {
                    if class >= 32 {
                        self.need(class)?;
                    } else {
                        self.class(class, c)?;
                    }
                }
                Ok(if self.kind(c) == Kind::Number { Ty::Num } else { Ty::Str })
            }
            _ => match self.variable()? {
                Some(ty) => Ok(ty),
                None if self.at_end() => Err("the statement stops short".to_string()),
                None if priority(c).is_some() => Err(format!("{} wants a value on its left", self.name(c))),
                None => Err(match self.kind(c) {
                    Kind::Command | Kind::Colour => {
                        format!("{} is a command, and this is an expression", self.name(c))
                    }
                    Kind::Item => format!("only PRINT takes {}", self.name(c)),
                    _ => format!("{} is not the start of a value", self.name(c)),
                }),
            },
        }
    }

    fn equation(c: u8) -> bool {
        matches!(c, b'=' | b'<' | b'>' | 0xc7 | 0xc8 | 0xc9)
    }
}

/// How tightly a binary operator binds, from the ROM's table at 27B0; a
/// function's operand binds tighter than any (16), unary minus at 9 and NOT at 4.
fn priority(c: u8) -> Option<u8> {
    Some(match c {
        b'^' => 10,
        b'*' | b'/' => 8,
        b'+' | b'-' => 6,
        b'=' | b'<' | b'>' | 0xc7..=0xc9 => 5,
        AND => 3,
        OR => 2,
        _ => return None,
    })
}

/// An operator waiting on SCANNING's stack for its right hand side.
#[derive(Clone, Copy)]
struct Op {
    priority: u8,
    /// The type it takes; USR takes either.
    operand: Option<Ty>,
    result: Ty,
    token: u8,
    binary: bool,
}

#[cfg(test)]
mod tests {
    use super::super::source::{tokenise_line, SourceOptions};
    use super::*;

    const OPTS: SourceOptions = SourceOptions { basic128: false, any_case: false, check_syntax: false };

    /// The line as the tokeniser writes it, checked.
    #[track_caller]
    fn check(text: &str) -> Result<(), String> {
        let line = tokenise_line(text, OPTS).unwrap_or_else(|e| panic!("{text}: {e}"));
        check_line(&line[4..], false)
    }

    #[track_caller]
    fn bad(text: &str) -> String {
        check(text).unwrap_err()
    }

    #[test]
    fn a_statement_starts_with_a_command() {
        check("10 CLS").unwrap();
        assert!(bad("10 a=1").contains("does not start a statement"));
        assert!(bad("10 PI").contains("does not start a statement"));
        // The empty statement the ROM allows, and the one it does not end.
        check("10 IF a=1 THEN : PRINT 1").unwrap();
        assert!(bad("10 CLS PRINT 1").contains("is not where a statement ends"));
        check("10 CLS: PRINT 1: STOP").unwrap();
    }

    #[test]
    fn the_operands_a_command_wants() {
        check("10 GO TO 100").unwrap();
        assert!(bad("10 GO TO").contains("stops short"));
        assert!(bad("10 GO TO :").contains("stops short"));
        check("10 RANDOMIZE").unwrap(); // a number may follow, or nothing
        check("10 RANDOMIZE USR 32768").unwrap();
        check("10 POKE 23609,50").unwrap();
        assert!(bad("10 POKE 23609").contains("expected \",\""));
        assert!(bad("10 POKE 23609;50").contains("expected \",\""));
        check("10 FOR n=1 TO 10").unwrap();
        check("10 FOR n=1 TO 10 STEP 2").unwrap();
        assert!(bad("10 FOR n=1 THEN 10").contains("expected \"TO\""));
        assert!(bad("10 FOR name=1 TO 10").contains("one letter"));
        check("10 NEXT n").unwrap();
        // DRAW takes two or three, CIRCLE always three.
        check("10 DRAW 10,20").unwrap();
        check("10 DRAW 10,20,1.5").unwrap();
        check("10 CIRCLE 128,88,40").unwrap();
        assert!(bad("10 CIRCLE 128,88").contains("stops short"));
    }

    #[test]
    fn expressions_keep_their_type() {
        check("10 LET a=1").unwrap();
        check("10 LET a$=\"x\"").unwrap();
        check("10 LET a$=CHR$ 65+\"x\"").unwrap();
        check("10 LET a=LEN b$").unwrap();
        assert!(bad("10 LET a=\"x\"").contains("number variable takes a number"));
        assert!(bad("10 LET a$=1").contains("string variable takes a string"));
        assert!(bad("10 PRINT AND b").contains("wants a value on its left"));
        assert!(bad("10 LET a=1+\"x\"").contains("two types meet"));
        assert!(bad("10 LET a=LEN 5").contains("expected a string"));
        assert!(bad("10 PRINT CHR$ \"a\"").contains("expected a number"));
        // An equation is a number whatever it compares.
        check("10 LET a=(b$=\"x\")").unwrap();
        check("10 IF a$<>\"\" AND b>1 THEN GO TO 10").unwrap();
        assert!(bad("10 IF a$ OR b THEN CLS").contains("\"OR\" wants a number"));
        // USR takes a string as well as an address; which letter it is, is only
        // looked at when the line runs.
        check("10 PRINT USR \"a\"").unwrap();
        check("10 PRINT USR \"ab\"").unwrap();
        check("10 POKE USR a$+1,0").unwrap();
    }

    #[test]
    fn operators_bind_by_the_roms_priorities() {
        // A function takes only its operand, so OR is left with a number.
        check("10 IF a=VAL \"2\" OR a=b THEN STOP").unwrap();
        check("10 IF n>LEN s$ OR n=1 THEN STOP").unwrap();
        // NOT binds looser than a comparison, so it is given a number.
        check("10 IF NOT k$=\"y\" THEN STOP").unwrap();
        check("10 PRINT -a^2, NOT NOT 1, 2^-1, +\"x\"").unwrap();
        check("10 PRINT a$ AND b<c, 1<2 OR \"a\"=\"b\"").unwrap();
        assert!(bad("10 PRINT \"a\"=\"b\"=\"c\"").contains("two types meet"));
        assert!(bad("10 PRINT \"a\"<b").contains("two types meet"));
        // Every operator needs its left hand side, = included.
        assert!(bad("10 PRINT =1").contains("wants a value on its left"));
        // A string function's value is a string: FN's type is its name's.
        check("10 LET a$=FN z$(1)").unwrap();
        check("10 LET a=VAL FN p$(1)").unwrap();
        assert!(bad("10 LET a=FN z$(1)").contains("number variable takes a number"));
    }

    #[test]
    fn variables_arrays_and_slices() {
        check("10 LET score=score+1").unwrap();
        assert!(bad("10 LET ab$=\"x\"").contains("one letter"));
        check("10 LET a$(2)=\"x\"").unwrap();
        check("10 PRINT a$(2 TO 4)").unwrap();
        check("10 PRINT a$( TO 4)").unwrap();
        check("10 PRINT a$(2 TO )").unwrap();
        check("10 PRINT \"abcde\"(2 TO 4)").unwrap();
        check("10 PRINT b(1,2)").unwrap();
        check("10 PRINT a$()").unwrap(); // all of it
        assert!(bad("10 PRINT a(2 TO 4)").contains("only a string can be sliced"));
        assert!(bad("10 PRINT a$(\"x\")").contains("an index is a number"));
        assert!(bad("10 NEXT n(1)").contains("not an array"));
        check("10 DIM a$(10,32)").unwrap();
        check("10 READ a,b$,c(2)").unwrap();
        assert!(bad("10 READ 1").contains("not a variable"));
        // A string's bracket takes subscripts, the last perhaps a slice, and any
        // number of slices may follow; an element or a slice can be assigned to.
        check("10 LET c$(i,1 TO 10)=x$: LET c$(i, TO 10)=x$").unwrap();
        check("10 LET a$=b$(i)(2 TO 4)+c$(1,2)(3)").unwrap();
        check("10 LET m$(x,y)(2)=\"e\": LET a$(h TO h+2)=\"   \"").unwrap();
        check("10 READ a$( TO 27),b$(1)(2)").unwrap();
        check("10 LET t$()=t$(u TO ): LET n=VAL p$()( TO t)").unwrap();
        check("10 PRINT (a$+\" \")( TO 1);(b$(y))(x);VAL (STR$ s)(k)").unwrap();
        check("10 PRINT \"abc\"()(2);INKEY$(1);SCREEN$ (1,2)(1)").unwrap();
        assert!(bad("10 PRINT (1)(2)").contains("only a string can be sliced"));
        assert!(bad("10 PRINT STR$ 5(1)").contains("only a string can be sliced"));
        assert!(bad("10 PRINT a$(1 TO 2 TO 3)").contains("expected \")\""));
        assert!(bad("10 DIM a$()").contains("not the start of a value"));
        assert!(bad("10 DIM a(1 TO 2)").contains("not a slice"));
    }

    #[test]
    fn the_items_print_takes() {
        check("10 PRINT").unwrap();
        check("10 PRINT AT 1,2;\"x\";TAB 5;a").unwrap();
        check("10 PRINT INK 2;PAPER 7;\"x\"").unwrap();
        check("10 PRINT #2;\"x\"").unwrap();
        check("10 PRINT \"a\",\"b\"'\"c\"").unwrap();
        check("10 INPUT \"name? \";a$").unwrap();
        check("10 INPUT LINE a$").unwrap();
        assert!(bad("10 INPUT LINE a").contains("INPUT LINE reads into a string"));
        assert!(bad("10 PRINT AT 1").contains("expected \",\""));
        // AT and TAB belong to PRINT, not to anything that wants a number.
        assert!(bad("10 LET a=AT 1,2").contains("only PRINT takes"));
        // A colour item ends in either a semicolon or a comma.
        check("10 PLOT INK 1;10,20").unwrap();
        check("10 PLOT INK 1,10,20").unwrap();
        check("10 DRAW INVERSE 1,10,20: CIRCLE INK 2;OVER 1,128,88,10").unwrap();
        assert!(bad("10 PLOT INK 1=2 TO 3").contains("expected \";\""));
        // Items need something between them.
        assert!(bad("10 PRINT AT 0,0\"x\"").contains("is not where a statement ends"));
        // INPUT prints what its brackets hold, colour items too, and reads into
        // an element or a slice as well as a variable.
        check("10 INPUT (a$;\" more?\");b$").unwrap();
        check("10 INPUT (INK 7;PAPER 2;\"x\");n").unwrap();
        check("10 INPUT LINE a$( TO 32): INPUT LINE b$(n,2)").unwrap();
        check("10 INPUT ;").unwrap();
        assert!(bad("10 INPUT").contains("stops short"));
        assert!(bad("10 INPUT a+1").contains("is not where a statement ends"));
        // LIST and LLIST take a stream.
        check("10 LIST #4;100: LIST #2,10: LLIST #3").unwrap();
        assert!(bad("10 LIST #2;").contains("stops short"));
    }

    #[test]
    fn functions_take_the_tightest_operand() {
        check("10 LET a=PEEK 23627+256*PEEK 23628").unwrap();
        check("10 RANDOMIZE USR (PEEK 23627+256*PEEK 23628)").unwrap();
        check("10 PRINT INT (a/2)").unwrap();
        check("10 PRINT SCREEN$ (1,2)").unwrap();
        check("10 PRINT ATTR (1,2)+1").unwrap();
        assert!(bad("10 PRINT ATTR 1,2").contains("expected \"(\""));
        check("10 PRINT FN s(2,3)").unwrap();
        check("10 DEF FN s(a,b)=a+b*2.5").unwrap();
        check("10 DEF FN p()=PI").unwrap();
        check("10 DEF FN j$(a$,n)=a$( TO n)").unwrap();
        assert!(bad("10 DEF FN sq(x)=x").contains("one letter"));
        assert!(bad("10 DEF FN s(x)").contains("expected \"=\""));
        assert!(bad("10 DEF FN p=PI").contains("expected \"(\""));
        assert!(bad("10 DEF FN s$(x)=x").contains("string function gives a string"));
        assert!(bad("10 PRINT FN ab(1)").contains("one letter"));
    }

    #[test]
    fn the_cassette_commands() {
        check("10 LOAD \"\"").unwrap();
        check("10 LOAD \"name\"CODE").unwrap();
        check("10 LOAD \"\"CODE 32768").unwrap();
        check("10 LOAD \"\"CODE 32768,1024").unwrap();
        check("10 LOAD \"\"SCREEN$").unwrap();
        check("10 SAVE \"name\"LINE 10").unwrap();
        check("10 SAVE \"name\"DATA a()").unwrap();
        check("10 VERIFY \"\"").unwrap();
        assert!(bad("10 LOAD CODE").contains("wants a name"));
        assert!(bad("10 MERGE \"\"CODE").contains("MERGE reads a program"));
        assert!(bad("10 LOAD \"\"LINE 10").contains("not a kind of file"));
        // Interface 1 and disc syntax is not 48K BASIC: it goes unread.
        check("10 LOAD *\"m\";1;\"name\"").unwrap();
        check("10 OPEN #4;\"b\"").unwrap();
        check("10 CAT 1").unwrap();
    }

    #[test]
    fn brackets_and_strings_have_to_close() {
        assert!(bad("10 PRINT (1+2").contains("bracket is left open"));
        assert!(bad("10 PRINT 1+2)").contains("never opened"));
        check("10 PRINT ((1+2)*3)").unwrap();
        check("10 REM PRINT (((").unwrap(); // REM takes the rest of the line
                                            // A colon or a keyword inside a string is only text.
        check("10 PRINT \"a: LET\"").unwrap();
        let deep = format!("10 PRINT {}1{}", "(".repeat(60), ")".repeat(60));
        assert!(bad(&deep).contains("nests deeper"));
    }

    /// The shapes a loader is written in, which are what an edit is most likely
    /// to be of.
    #[test]
    fn the_lines_a_loader_is_made_of() {
        for text in [
            "10 CLEAR VAL \"24999\"",
            "20 PAPER 0: INK 0: BORDER 0: CLS",
            "30 PRINT AT 11,6;INK 6;\"PRESS ANY KEY\"",
            "40 IF INKEY$=\"\" THEN GO TO 40",
            "50 LOAD \"\"SCREEN$ : LOAD \"\"CODE 25000",
            "60 POKE 23739,111: RANDOMIZE USR 25000",
            "70 FOR f=0 TO 21: READ a: POKE USR \"a\"+f,a: NEXT f",
            "80 DATA 60,66,129,129,129,129,66,60",
            "90 LET a$=a$( TO LEN a$-1)+CHR$ (CODE b$+1)",
            "100 PRINT #0;AT 0,0;FLASH 1;\"WAIT\";FLASH 0",
            "110 DEF FN r(n)=INT (RND*n)+1",
            "120 IF FN r(6)>3 AND NOT a THEN LET s=s+VAL \"10\": GO SUB 9000",
            "130 PLOT 0,0: DRAW OVER 1;255,175",
            "140 INPUT \"Name? \";LINE n$",
            "150 DIM q(10,10): DIM n$(3,8)",
            "160 SAVE \"game\"CODE 25000,1000: VERIFY \"game\"CODE",
            "170 BEEP .05,n*2: PAUSE 0: RETURN",
            "180 IF a=1 THEN LET b=2: GO TO 30",
            "190 LET a=b(1)*c(2,3)",
            "200 INK 2: PAPER 7: FLASH 0",
            "210 LET a$=STR$ (n*2)+\"!\"",
            "220 PRINT \"x\";: PRINT \"y\"",
            "230 RESTORE 100: READ a$,b",
            "240 LET x=INT (RND*10)+1",
            "250 IF NOT a THEN RETURN",
            "260 FOR i=1 TO LEN a$: PRINT a$(i);: NEXT i",
            "270 POKE 23606,PEEK 23606+1",
            "280 LET a=VAL \"1e3\": LET b$=VAL$ \"a$\"",
            "290 LPRINT TAB 5;\"x\"",
            "300 PAUSE 50: CLS : GO SUB 200",
            "310 PRINT AT 0,0;",
            "320 LET a=(b>c)-(b<c)",
            "330 IF a$(1)=\"y\" OR a$(1)=\"Y\" THEN GO TO 10",
            "340 PLOT 0,0: DRAW 255,0: DRAW 0,175",
            "350 OUT 254,7: BORDER 7",
            "360 LET n=CODE INKEY$",
            "370 PRINT POINT (1,2);ATTR (3,4);SCREEN$ (5,6)",
            "9999 REM (C) nobody at all: GO TO \" not BASIC at all",
        ] {
            check(text).unwrap_or_else(|e| panic!("{text}: {e}"));
        }
    }

    #[test]
    fn the_128k_keywords_are_only_that_with_128k_basic() {
        let basic128 = SourceOptions { basic128: true, ..OPTS };
        let line = tokenise_line("10 PLAY \"abc\"", basic128).unwrap();
        check_line(&line[4..], true).unwrap();
        // The same bytes are the graphics T and U to a 48K program.
        assert!(check_line(&line[4..], false).unwrap_err().contains("does not start a statement"));
    }
}
