//! C# type declarations and type references from the official Tree-sitter
//! grammar (`tree-sitter-c-sharp`).
//!
//! Only syntax is used: comments and string literals are their own nodes and
//! never yield declarations; subtrees the parser could not recover (`ERROR`)
//! are skipped. Nothing is compiled or type-checked, so references are names
//! as written (resolution happens in [`crate::detail`]).

use anyhow::{anyhow, Result};
use tree_sitter::{Node, Parser};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Kind {
    Class,
    Interface,
    Struct,
    Enum,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RefKind {
    /// Entry of the declaration's base list.
    Base,
    Field,
    Property,
    /// `new T(...)` inside the type's body.
    New,
}

/// A type name as written in the source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeRef {
    pub name: String,
    /// Number of generic arguments (`List<T>` → 1).
    pub arity: usize,
    /// `A.B` in `A.B.Name`, without spaces.
    pub qualifier: Option<String>,
    /// 1-based line of the name.
    pub line: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decl {
    pub kind: Kind,
    pub name: String,
    pub type_params: Vec<String>,
    /// Dotted namespace (`""` for the global namespace).
    pub namespace: String,
    /// Enclosing types, outermost first: (name, arity).
    pub outer: Vec<(String, usize)>,
    /// 1-based inclusive line range of the whole declaration.
    pub start_line: usize,
    pub end_line: usize,
    pub partial: bool,
    pub refs: Vec<(RefKind, TypeRef)>,
}

#[derive(Debug, Default)]
pub struct File {
    /// Namespaces imported with `using N;` anywhere in the file (aliases and
    /// `using static` are ignored).
    pub usings: Vec<String>,
    pub decls: Vec<Decl>,
    /// The parser had to recover from syntax errors somewhere.
    pub has_errors: bool,
}

pub fn parse(text: &str) -> Result<File> {
    let mut parser = Parser::new();
    parser
        .set_language(&tree_sitter_c_sharp::LANGUAGE.into())
        .map_err(|e| anyhow!("loading the C# grammar: {e}"))?;
    let tree = parser.parse(text, None).ok_or_else(|| anyhow!("the C# parser gave no tree"))?;
    let root = tree.root_node();
    let mut file = File { has_errors: root.has_error(), ..File::default() };
    let mut w = Walker { src: text.as_bytes(), file: &mut file };
    w.children(root, "", &[], None);
    Ok(file)
}

struct Walker<'a> {
    src: &'a [u8],
    file: &'a mut File,
}

const TYPE_DECLS: &[(&str, Kind)] = &[
    ("class_declaration", Kind::Class),
    ("interface_declaration", Kind::Interface),
    ("struct_declaration", Kind::Struct),
    ("enum_declaration", Kind::Enum),
];

impl Walker<'_> {
    fn text(&self, n: Node) -> String {
        n.utf8_text(self.src).unwrap_or_default().to_string()
    }

    /// Walk the children of `node`; a file-scoped namespace applies to the
    /// declarations after it (and to its own children).
    fn children(&mut self, node: Node, ns: &str, outer: &[(String, usize)], cur: Option<usize>) {
        let mut ns = ns.to_string();
        let mut c = node.walk();
        let kids: Vec<Node> = node.children(&mut c).collect();
        for k in kids {
            if k.kind() == "file_scoped_namespace_declaration" {
                if let Some(name) = k.child_by_field_name("name") {
                    ns = join(&ns, &compact(&self.text(name)));
                }
                self.children(k, &ns, outer, cur);
                continue;
            }
            self.node(k, &ns, outer, cur);
        }
    }

    fn node(&mut self, node: Node, ns: &str, outer: &[(String, usize)], cur: Option<usize>) {
        let kind = node.kind();
        if node.is_error() || node.is_missing() || is_comment_or_literal(kind) {
            return;
        }
        match kind {
            "namespace_declaration" => {
                let name = node.child_by_field_name("name").map(|n| compact(&self.text(n))).unwrap_or_default();
                let ns = join(ns, &name);
                self.children(node, &ns, outer, None);
            }
            "using_directive" => {
                let t = compact(&self.text(node));
                let t = t.strip_prefix("global").unwrap_or(&t);
                if let Some(rest) = t.strip_prefix("using") {
                    let rest = rest.trim_end_matches(';');
                    if !rest.is_empty() && !rest.contains('=') && !rest.starts_with("static") {
                        self.file.usings.push(rest.to_string());
                    }
                }
            }
            _ if TYPE_DECLS.iter().any(|(k, _)| *k == kind) => self.type_decl(node, ns, outer),
            "field_declaration" | "event_field_declaration" => {
                if let Some(i) = cur {
                    let decl = first_child_of(node, "variable_declaration");
                    if let Some(t) = decl.and_then(type_child) {
                        self.add_refs(i, RefKind::Field, t);
                    }
                }
                self.children(node, ns, outer, cur);
            }
            "property_declaration" => {
                if let (Some(i), Some(t)) = (cur, type_child(node)) {
                    self.add_refs(i, RefKind::Property, t);
                }
                self.children(node, ns, outer, cur);
            }
            "object_creation_expression" => {
                if let (Some(i), Some(t)) = (cur, type_child(node)) {
                    self.add_refs(i, RefKind::New, t);
                }
                self.children(node, ns, outer, cur);
            }
            _ => self.children(node, ns, outer, cur),
        }
    }

    fn type_decl(&mut self, node: Node, ns: &str, outer: &[(String, usize)]) {
        let kind = TYPE_DECLS.iter().find(|(k, _)| *k == node.kind()).map(|(_, k)| *k).unwrap();
        let Some(name_node) = node.child_by_field_name("name").or_else(|| first_child_of(node, "identifier")) else {
            return;
        };
        let name = self.text(name_node);
        let type_params: Vec<String> = first_child_of(node, "type_parameter_list")
            .map(|l| {
                named(l)
                    .into_iter()
                    .filter(|p| p.kind() == "type_parameter")
                    .filter_map(|p| p.child_by_field_name("name").or_else(|| first_child_of(p, "identifier")))
                    .map(|n| self.text(n))
                    .collect()
            })
            .unwrap_or_default();
        let partial = named(node).iter().any(|m| m.kind() == "modifier" && self.text(*m) == "partial");
        let idx = self.file.decls.len();
        self.file.decls.push(Decl {
            kind,
            name: name.clone(),
            type_params: type_params.clone(),
            namespace: ns.to_string(),
            outer: outer.to_vec(),
            start_line: node.start_position().row + 1,
            end_line: node.end_position().row + 1,
            partial,
            refs: Vec::new(),
        });
        if let Some(bases) = first_child_of(node, "base_list") {
            for b in named(bases) {
                let t = match b.kind() {
                    "argument_list" => continue,
                    "primary_constructor_base_type" => match type_child(b) {
                        Some(t) => t,
                        None => continue,
                    },
                    _ => b,
                };
                // Only the base type itself; its generic arguments are not bases.
                if let Some(head) = self.type_refs(t).into_iter().next() {
                    self.push_ref(idx, RefKind::Base, head);
                }
            }
        }
        if kind == Kind::Enum {
            return;
        }
        let mut inner = outer.to_vec();
        inner.push((name, type_params.len()));
        for body in named(node).into_iter().filter(|c| c.kind() == "declaration_list") {
            self.children(body, ns, &inner, Some(idx));
        }
    }

    fn add_refs(&mut self, idx: usize, kind: RefKind, t: Node) {
        for r in self.type_refs(t) {
            self.push_ref(idx, kind, r);
        }
    }

    fn push_ref(&mut self, idx: usize, kind: RefKind, r: TypeRef) {
        let d = &mut self.file.decls[idx];
        if r.qualifier.is_none() && d.type_params.contains(&r.name) {
            return; // a type parameter, not a type
        }
        d.refs.push((kind, r));
    }

    /// Type names in a type node: the type itself first, then generic
    /// arguments, array/nullable element types, tuple elements.
    fn type_refs(&self, n: Node) -> Vec<TypeRef> {
        let line = n.start_position().row + 1;
        match n.kind() {
            "identifier" => vec![TypeRef { name: self.text(n), arity: 0, qualifier: None, line }],
            "generic_name" => {
                let Some(id) = n.child_by_field_name("name").or_else(|| first_child_of(n, "identifier")) else {
                    return Vec::new();
                };
                let args: Vec<Node> = first_child_of(n, "type_argument_list").map(named).unwrap_or_default();
                let mut out = vec![TypeRef { name: self.text(id), arity: args.len(), qualifier: None, line }];
                for a in args {
                    out.extend(self.type_refs(a));
                }
                out
            }
            "qualified_name" => {
                let kids = named(n);
                let qual = n.child_by_field_name("qualifier").or_else(|| kids.first().copied());
                let name = n.child_by_field_name("name").or_else(|| kids.last().copied());
                let (Some(qual), Some(name)) = (qual, name) else { return Vec::new() };
                let mut out = self.type_refs(name);
                if let Some(head) = out.first_mut() {
                    head.qualifier = Some(strip_generics(&compact(&self.text(qual))));
                }
                out
            }
            "tuple_element" => type_child(n).map(|t| self.type_refs(t)).unwrap_or_default(),
            "array_type" | "nullable_type" | "pointer_type" | "ref_type" | "scoped_type" | "tuple_type" => {
                named(n).into_iter().flat_map(|c| self.type_refs(c)).collect()
            }
            _ => Vec::new(), // predefined (int, string), var, aliases, expressions
        }
    }
}

fn is_comment_or_literal(kind: &str) -> bool {
    kind == "comment"
        || kind.ends_with("string_literal")
        || kind == "interpolated_string_expression"
        || kind == "character_literal"
}

fn named(n: Node) -> Vec<Node> {
    let mut c = n.walk();
    n.named_children(&mut c).collect()
}

fn first_child_of<'t>(n: Node<'t>, kind: &str) -> Option<Node<'t>> {
    named(n).into_iter().find(|c| c.kind() == kind)
}

/// The `type` field, or the first child that looks like a type.
fn type_child(n: Node) -> Option<Node> {
    n.child_by_field_name("type").or_else(|| {
        named(n).into_iter().find(|c| {
            matches!(
                c.kind(),
                "identifier"
                    | "generic_name"
                    | "qualified_name"
                    | "array_type"
                    | "nullable_type"
                    | "pointer_type"
                    | "tuple_type"
                    | "predefined_type"
                    | "implicit_type"
            )
        })
    })
}

fn compact(s: &str) -> String {
    s.chars().filter(|c| !c.is_whitespace()).collect()
}

fn strip_generics(s: &str) -> String {
    let mut out = String::new();
    let mut depth = 0usize;
    for c in s.chars() {
        match c {
            '<' => depth += 1,
            '>' => depth = depth.saturating_sub(1),
            _ if depth == 0 => out.push(c),
            _ => {}
        }
    }
    out
}

fn join(ns: &str, name: &str) -> String {
    match (ns.is_empty(), name.is_empty()) {
        (true, _) => name.to_string(),
        (_, true) => ns.to_string(),
        _ => format!("{ns}.{name}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sexp(text: &str) -> String {
        let mut p = Parser::new();
        p.set_language(&tree_sitter_c_sharp::LANGUAGE.into()).unwrap();
        p.parse(text, None).unwrap().root_node().to_sexp()
    }

    fn summary(f: &File) -> Vec<String> {
        f.decls
            .iter()
            .map(|d| {
                let outer: Vec<&str> = d.outer.iter().map(|(n, _)| n.as_str()).collect();
                format!(
                    "{:?} {}|{}|{}|{}-{}{}",
                    d.kind,
                    d.namespace,
                    outer.join("."),
                    d.name,
                    d.start_line,
                    d.end_line,
                    if d.partial { " partial" } else { "" }
                )
            })
            .collect()
    }

    #[test]
    fn declarations_namespaces_nesting_and_partial() {
        let src = "\
using System;
using Banco.Modelos;
using Alias = System.Text;
using static System.Math;
namespace Banco.Servicios
{
    // class EnComentario { }
    public partial class Cajero<T> : Base, IServicio
    {
        string s = \"class EnLiteral { }\";
        private Cuenta cuenta;
        public List<Movimiento> Movimientos { get; set; }
        T valor;
        void Abrir() { var r = new Registro(1); }
        public enum Estado { Abierto, Cerrado }
        struct Punto { Modelos.Cuenta c; }
    }
    interface IServicio : IDisposable { }
}
";
        let f = parse(src).unwrap();
        assert!(!f.has_errors, "{}", sexp(src));
        assert_eq!(f.usings, ["System", "Banco.Modelos"], "{}", sexp(src));
        assert_eq!(
            summary(&f),
            [
                "Class Banco.Servicios||Cajero|8-17 partial",
                "Enum Banco.Servicios|Cajero|Estado|15-15",
                "Struct Banco.Servicios|Cajero|Punto|16-16",
                "Interface Banco.Servicios||IServicio|18-18",
            ],
            "{}",
            sexp(src)
        );
        let refs = |i: usize| -> Vec<String> {
            f.decls[i]
                .refs
                .iter()
                .map(|(k, r)| {
                    let q = r.qualifier.as_deref().map(|q| format!("{q}.")).unwrap_or_default();
                    format!("{k:?} {q}{}/{}@{}", r.name, r.arity, r.line)
                })
                .collect()
        };
        assert_eq!(
            refs(0),
            [
                "Base Base/0@8",
                "Base IServicio/0@8",
                "Field Cuenta/0@11",
                "Property List/1@12",
                "Property Movimiento/0@12",
                "New Registro/0@14",
            ],
            "{}",
            sexp(src)
        );
        assert_eq!(refs(2), ["Field Modelos.Cuenta/0@16"]);
        assert_eq!(refs(3), ["Base IDisposable/0@18"]);
    }

    #[test]
    fn file_scoped_namespace_and_generic_base() {
        let src = "namespace Banco.Datos;\n\npublic class Repo : RepoBase<Cuenta>\n{\n}\n";
        let f = parse(src).unwrap();
        assert_eq!(summary(&f), ["Class Banco.Datos||Repo|3-5"], "{}", sexp(src));
        assert_eq!(f.decls[0].refs.len(), 1);
        assert_eq!(f.decls[0].refs[0].1.name, "RepoBase");
        assert_eq!(f.decls[0].refs[0].1.arity, 1);
    }
}
