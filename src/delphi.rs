//! Delphi units: unit name, `uses` clauses and class declarations, from a
//! small case-insensitive lexer that skips comments (`{…}`, `(*…*)`, `//`),
//! compiler directives and string literals. It is not a Pascal parser: it
//! recognises `Name = class`, `Name = class(Base, …)` and `Name<T> = class`
//! inside the token stream, and skips forward declarations (`= class;`),
//! metaclasses (`= class of`) and helpers (`= class helper for`).

#[derive(Debug, Clone, PartialEq, Eq)]
enum Tok {
    Ident(String),
    Sym(char),
    Str,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Unit {
    /// Name after `unit` (dotted names kept), if the file has a unit header.
    pub name: Option<String>,
    /// 1-based line of the unit name.
    pub line: usize,
    /// Unit names in `uses` clauses, with their line.
    pub uses: Vec<(String, usize)>,
    pub classes: Vec<Class>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Class {
    pub name: String,
    /// 1-based line of the class name in its declaration.
    pub line: usize,
    /// Base class and interfaces, as written, with their line.
    pub bases: Vec<(String, usize)>,
}

fn lex(text: &str) -> Vec<(Tok, usize)> {
    let c: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let (mut i, mut line) = (0usize, 1usize);
    let count = |s: &[char]| s.iter().filter(|&&ch| ch == '\n').count();
    while i < c.len() {
        let ch = c[i];
        match ch {
            '\n' => {
                line += 1;
                i += 1;
            }
            _ if ch.is_whitespace() => i += 1,
            '{' => {
                let end = c[i..].iter().position(|&x| x == '}').map_or(c.len(), |p| i + p + 1);
                line += count(&c[i..end]);
                i = end;
            }
            '(' if c.get(i + 1) == Some(&'*') => {
                let mut end = c.len();
                let mut j = i + 2;
                while j + 1 < c.len() {
                    if c[j] == '*' && c[j + 1] == ')' {
                        end = j + 2;
                        break;
                    }
                    j += 1;
                }
                line += count(&c[i..end]);
                i = end;
            }
            '/' if c.get(i + 1) == Some(&'/') => {
                while i < c.len() && c[i] != '\n' {
                    i += 1;
                }
            }
            '\'' => {
                // 'it''s' — a doubled quote stays inside the literal.
                let start = line;
                i += 1;
                while i < c.len() {
                    if c[i] == '\'' {
                        if c.get(i + 1) == Some(&'\'') {
                            i += 2;
                            continue;
                        }
                        i += 1;
                        break;
                    }
                    if c[i] == '\n' {
                        line += 1; // unterminated literal: stop at end of line
                        i += 1;
                        break;
                    }
                    i += 1;
                }
                out.push((Tok::Str, start));
            }
            '#' => {
                // Character code (#13, #$0D).
                i += 1;
                while i < c.len() && (c[i].is_ascii_alphanumeric() || c[i] == '$') {
                    i += 1;
                }
                out.push((Tok::Str, line));
            }
            _ if ch.is_alphabetic() || ch == '_' || ch == '&' => {
                let start = if ch == '&' { i + 1 } else { i };
                i += 1;
                while i < c.len() && (c[i].is_alphanumeric() || c[i] == '_') {
                    i += 1;
                }
                out.push((Tok::Ident(c[start..i].iter().collect()), line));
            }
            _ if ch.is_ascii_digit() || ch == '$' => {
                i += 1;
                while i < c.len() && (c[i].is_ascii_alphanumeric() || c[i] == '.' && c.get(i + 1).is_some_and(char::is_ascii_digit)) {
                    i += 1;
                }
            }
            _ => {
                out.push((Tok::Sym(ch), line));
                i += 1;
            }
        }
    }
    out
}

fn is_kw(t: &Tok, kw: &str) -> bool {
    matches!(t, Tok::Ident(s) if s.eq_ignore_ascii_case(kw))
}

/// `A.B.C` starting at `i`; returns the dotted name and the index after it.
fn dotted(toks: &[(Tok, usize)], mut i: usize) -> Option<(String, usize)> {
    let Some((Tok::Ident(first), _)) = toks.get(i) else { return None };
    let mut name = first.clone();
    i += 1;
    while let (Some((Tok::Sym('.'), _)), Some((Tok::Ident(next), _))) = (toks.get(i), toks.get(i + 1)) {
        name.push('.');
        name.push_str(next);
        i += 2;
    }
    Some((name, i))
}

/// Skip a balanced `<…>` starting at `i` (which must be `<`).
fn skip_generic(toks: &[(Tok, usize)], mut i: usize) -> usize {
    let mut depth = 0usize;
    while let Some((t, _)) = toks.get(i) {
        match t {
            Tok::Sym('<') => depth += 1,
            Tok::Sym('>') => {
                depth -= 1;
                if depth == 0 {
                    return i + 1;
                }
            }
            Tok::Sym(';') => return i,
            _ => {}
        }
        i += 1;
    }
    i
}

pub fn parse(text: &str) -> Unit {
    let toks = lex(text);
    let mut unit = Unit::default();
    let mut i = 0;
    while i < toks.len() {
        let (t, line) = &toks[i];
        if is_kw(t, "unit") && unit.name.is_none() && i == 0 {
            if let Some((name, next)) = dotted(&toks, i + 1) {
                unit.name = Some(name);
                unit.line = toks[i + 1].1;
                i = next;
                continue;
            }
        }
        if is_kw(t, "uses") {
            i += 1;
            while let Some((name, next)) = dotted(&toks, i) {
                unit.uses.push((name, toks[i].1));
                i = next;
                if is_kw(&toks.get(i).map(|t| t.0.clone()).unwrap_or(Tok::Str), "in") {
                    i += 2; // in 'path.pas'
                }
                match toks.get(i) {
                    Some((Tok::Sym(','), _)) => i += 1,
                    _ => break,
                }
            }
            continue;
        }
        if *t == Tok::Sym('=') {
            if let Some(class) = class_at(&toks, i) {
                unit.classes.push(class);
            }
        }
        let _ = line;
        i += 1;
    }
    unit
}

/// A class declaration whose `=` is at `eq`.
fn class_at(toks: &[(Tok, usize)], eq: usize) -> Option<Class> {
    let mut j = eq + 1;
    if toks.get(j).is_some_and(|t| is_kw(&t.0, "packed")) {
        j += 1;
    }
    if !toks.get(j).is_some_and(|t| is_kw(&t.0, "class")) {
        return None;
    }
    j += 1;
    match toks.get(j).map(|t| &t.0) {
        Some(Tok::Sym(';')) => return None, // forward declaration
        Some(t) if is_kw(t, "of") || is_kw(t, "helper") => return None,
        _ => {}
    }
    while toks.get(j).is_some_and(|t| is_kw(&t.0, "sealed") || is_kw(&t.0, "abstract")) {
        j += 1;
    }
    // Name before `=`, possibly generic: `TLista<T> = class`.
    let mut k = eq.checked_sub(1)?;
    if toks[k].0 == Tok::Sym('>') {
        let mut depth = 0usize;
        loop {
            match toks[k].0 {
                Tok::Sym('>') => depth += 1,
                Tok::Sym('<') => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                _ => {}
            }
            k = k.checked_sub(1)?;
        }
        k = k.checked_sub(1)?;
    }
    let (Tok::Ident(name), line) = &toks[k] else { return None };
    // Must start a type declaration: after `type`, `;` or a visibility section.
    let before = k.checked_sub(1).map(|p| &toks[p].0);
    let starts = match before {
        None => false,
        Some(Tok::Sym(';')) => true,
        Some(t) => ["type", "private", "protected", "public", "published", "strict"].iter().any(|kw| is_kw(t, kw)),
    };
    if !starts {
        return None;
    }
    let mut bases = Vec::new();
    if toks.get(j).is_some_and(|t| t.0 == Tok::Sym('(')) {
        j += 1;
        while let Some((base, next)) = dotted(toks, j) {
            bases.push((base, toks[j].1));
            j = next;
            if toks.get(j).is_some_and(|t| t.0 == Tok::Sym('<')) {
                j = skip_generic(toks, j);
            }
            match toks.get(j) {
                Some((Tok::Sym(','), _)) => j += 1,
                _ => break,
            }
        }
    }
    Some(Class { name: name.clone(), line: *line, bases })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unit_uses_and_classes() {
        let src = "\
UNIT Facturas.Core;
{ TComentario = class(TObject) }
interface
Uses
  SysUtils, Classes,
  Banco.Cuentas in 'Banco.Cuentas.pas', (* TOtro = class *) Comun;
type
  TAdelantada = class;
  TMeta = class of TFactura;
  // TLinea = class
  TFactura = class(TDocumento, IImprimible)
    Texto: string; // 'TFalsa = class'
  end;
  TAyuda = class helper for TFactura end;
  TLista<T> = class(TList<T>)
  end;
  TAdelantada = Class Sealed
  end;
const
  S = 'TCadena = class(X)';
implementation
uses Utilidades;
end.
";
        let u = parse(src);
        assert_eq!(u.name.as_deref(), Some("Facturas.Core"));
        assert_eq!(u.line, 1);
        let uses: Vec<(&str, usize)> = u.uses.iter().map(|(n, l)| (n.as_str(), *l)).collect();
        assert_eq!(
            uses,
            [("SysUtils", 5), ("Classes", 5), ("Banco.Cuentas", 6), ("Comun", 6), ("Utilidades", 22)]
        );
        let classes: Vec<(&str, usize, Vec<&str>)> = u
            .classes
            .iter()
            .map(|c| (c.name.as_str(), c.line, c.bases.iter().map(|(b, _)| b.as_str()).collect()))
            .collect();
        assert_eq!(
            classes,
            [
                ("TFactura", 11, vec!["TDocumento", "IImprimible"]),
                ("TLista", 15, vec!["TList"]),
                ("TAdelantada", 17, vec![]),
            ]
        );
    }

    #[test]
    fn multiline_comments_keep_line_numbers() {
        let src = "unit U;\n{ uno\n dos }\n(* tres\n cuatro *)\ntype\n  TX = class\n  end;\n";
        let u = parse(src);
        assert_eq!(u.classes[0].line, 7);
        // A file without a unit header (e.g. a program) has no name.
        assert_eq!(parse("program P;\nbegin end.\n").name, None);
    }
}
