//! `kortex build --detail types`: one note per C# type and per Delphi unit
//! and class, linked to the basic view. Synthetic fixtures in temporary
//! directories; every command is a separate process.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::{json, Value};
use tempfile::TempDir;

mod common;
use common::cp1252;

use kortex::obsidian::file_url;

struct Env {
    out: TempDir,
    src: TempDir,
}

impl Env {
    fn empty() -> Self {
        Env { out: TempDir::new().unwrap(), src: TempDir::new().unwrap() }
    }

    fn put(&self, rel: &str, bytes: &[u8]) {
        let p = self.src.path().join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, bytes).unwrap();
    }

    fn obsidian(&self) -> PathBuf {
        self.out.path().join("Obsidian")
    }

    fn kortex(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_kortex"))
            .env_remove("KORTEX_DATA_DIR")
            .arg("--data-dir")
            .arg(self.out.path().join("datos"))
            .args(args)
            .output()
            .unwrap()
    }

    fn build(&self, extra: &[&str]) -> Output {
        let src = self.src.path().to_str().unwrap().to_string();
        let obs = self.obsidian().to_str().unwrap().to_string();
        let mut args = vec!["build", "legado", src.as_str(), "--obsidian", obs.as_str(), "--code", "--no-mcp"];
        args.extend_from_slice(extra);
        self.kortex(&args)
    }

    fn ok_build(&self, extra: &[&str]) -> String {
        let out = self.build(extra);
        let so = String::from_utf8(out.stdout).unwrap();
        assert!(out.status.success(), "{so}\n{}", String::from_utf8_lossy(&out.stderr));
        so
    }

    fn path(&self, rel: &str) -> String {
        self.src.path().join(rel).canonicalize().unwrap().to_string_lossy().into_owned()
    }

    fn note(&self, rel: &str) -> String {
        let p = self.obsidian().join("Kortex/legado").join(rel);
        fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
    }

    /// `[rel:loc](file://…)` as written in the notes.
    fn cite(&self, rel: &str, loc: &str) -> String {
        format!("[{rel}:{loc}]({})", file_url(&self.path(rel)))
    }
}

fn snapshot(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut out = BTreeMap::new();
    if !dir.exists() {
        return out;
    }
    for e in fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() {
            out.extend(snapshot(&p));
        } else {
            out.insert(p.clone(), fs::read(&p).unwrap());
        }
    }
    out
}

fn wikilinks(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(i) = rest.find("[[") {
        let after = &rest[i + 2..];
        let end = after.find("]]").expect("unclosed wikilink");
        out.push(after[..end].split('|').next().unwrap().to_string());
        rest = &after[end + 2..];
    }
    out
}

fn names_in(dir: &Path) -> BTreeSet<String> {
    fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().trim_end_matches(".md").to_string())
        .collect()
}

const BASE_CS: &str = "namespace Banco\n{\n    public abstract class EntidadBase { }\n    public interface IAuditable { }\n}\n";
const CUENTA_CS: &str = "\
namespace Banco.Modelos
{
    // public class Fantasma { }
    public partial class Cuenta : EntidadBase, IAuditable
    {
        private Movimiento ultimo;
        private string nota = \"class EnLiteral { }\";
    }
}
";
const CUENTA_SALDO_CS: &str = "\
namespace Banco.Modelos
{
    public partial class Cuenta
    {
        public decimal Saldo { get; set; }
        public List<Movimiento> Historial { get; set; }
    }
}
";
const MOVIMIENTO_CS: &str = "namespace Banco.Modelos;\n\npublic struct Movimiento { }\npublic enum TipoMovimiento { Debito, Credito }\n";
const CAJERO_CS: &str = "\
using Banco.Modelos;
using Facturas.Modelos;
using System.Collections.Generic;

namespace Banco.Servicios
{
    public class Cajero
    {
        private Cuenta cuenta;
        private Banco.Modelos.Movimiento mov;
        private Dictionary<string, int> cache;
        public void Abrir() { var r = new Registro(); }
        public class Registro { }
    }
}
";
const FACTURAS_CUENTA_CS: &str = "namespace Facturas.Modelos\n{\n    public class Cuenta : Banco.EntidadBase { }\n}\n";
const FACTURACION_PAS: &str = "\
unit Facturacion;
{ Módulo de facturación: TFantasma = class(TObject) }
interface
uses
  SysUtils, Clientes, Comun;
type
  TDocumento = class;
  TDocumentoClase = class of TDocumento;
  TDocumento = class(TObject)
  end;
  TFactura = class(TDocumento)
    Texto: string; // 'TFalsa = class'
    Nota: string;
  end;
implementation
const S = 'TCadena = class(X)';
end.
";
const CLIENTES_PAS: &str = "unit Clientes;\ninterface\nuses Facturacion;\ntype\n  TCliente = class(TPersistent)\n  end;\nimplementation\nend.\n";

fn legacy_fixture() -> Env {
    let env = Env::empty();
    env.put("Banco/Banco.csproj", b"<Project Sdk=\"Microsoft.NET.Sdk\" />\n");
    env.put("Banco/Base.cs", BASE_CS.as_bytes());
    env.put("Banco/Modelos/Cuenta.cs", CUENTA_CS.as_bytes());
    env.put("Banco/Modelos/Cuenta.Saldo.cs", CUENTA_SALDO_CS.as_bytes());
    env.put("Banco/Modelos/Movimiento.cs", MOVIMIENTO_CS.as_bytes());
    env.put("Banco/Servicios/Cajero.cs", CAJERO_CS.as_bytes());
    env.put("Facturas/Facturas.csproj", b"<Project Sdk=\"Microsoft.NET.Sdk\" />\n");
    env.put("Facturas/Modelos/Cuenta.cs", FACTURAS_CUENTA_CS.as_bytes());
    env.put("Legacy/Legacy.dpr", b"program Legacy;\nuses Facturacion, Clientes;\nbegin\nend.\n");
    // Windows-1252 bytes: decoded with the same fallback as ingestion.
    env.put("Legacy/Facturacion.pas", &cp1252(FACTURACION_PAS));
    env.put("Legacy/Clientes.pas", CLIENTES_PAS.as_bytes());
    env.put("Legacy/Comun.pas", b"unit Comun;\ninterface\nimplementation\nend.\n");
    env.put("Herramientas/Comun.pas", b"unit Comun;\ninterface\nimplementation\nend.\n");
    env
}

const TYPES: [&str; 11] = [
    "Cajero",
    "Cajero.Registro",
    "Cuenta (Banco.Modelos)",
    "Cuenta (Facturas.Modelos)",
    "EntidadBase",
    "IAuditable",
    "Movimiento",
    "TCliente",
    "TDocumento",
    "TFactura",
    "TipoMovimiento",
];
const UNITS: [&str; 4] = ["Clientes", "Comun (unidad, Herramientas)", "Comun (unidad, Legacy)", "Facturacion"];

#[test]
fn detail_types_one_note_per_component_linked_cited_and_protected() {
    let env = legacy_fixture();
    let src_before = snapshot(env.src.path());
    let obs = env.obsidian();
    let kortex_dir = obs.join("Kortex/legado");

    // Basic view first (the default), then a foreign graph.json.
    let so = env.ok_build(&[]);
    assert!(so.contains("13 added"), "{so}");
    assert!(so.contains("5 notes (3 projects, 1 folder groups, 13 sources)"), "{so}");
    assert!(!so.contains("detail:"), "{so}");
    assert!(!kortex_dir.join("Detalle").exists());
    let basic = snapshot(&kortex_dir);
    fs::create_dir_all(obs.join(".obsidian")).unwrap();
    let foreign = json!({
        "colorGroups": [{ "query": "path:Apuntes", "color": { "a": 1, "rgb": 255 } }],
        "showTags": true,
        "repelStrength": 12,
    });
    fs::write(obs.join(".obsidian/graph.json"), serde_json::to_vec(&foreign).unwrap()).unwrap();

    // Same invocation with the detail level.
    let so = env.ok_build(&["--detail", "types", "--style-graph", "--graph-size", "large"]);
    assert!(so.contains("0 added, 0 updated, 13 unchanged"), "{so}");
    assert!(
        so.contains(
            "detail: 8 C# types (5 classes), 4 Delphi units, 3 Delphi classes; 10 links; \
             omitted references: 2 ambiguous, 5 not in the index"
        ),
        "{so}"
    );
    // 5 basic notes + index + 11 types/classes + 4 units.
    assert!(so.contains("21 notes"), "{so}");
    for rel in basic.keys() {
        let rel = rel.strip_prefix(&obs).unwrap().display().to_string();
        assert!(so.contains(&format!("unchanged {rel}")), "{rel}: {so}");
    }
    // The basic map and group notes are byte for byte the same.
    for (p, bytes) in &basic {
        assert_eq!(&fs::read(p).unwrap(), bytes, "{}", p.display());
    }

    // One note per component; nothing from comments, literals, forward
    // declarations, `class of` or other files.
    let det = kortex_dir.join("Detalle");
    assert_eq!(names_in(&det.join("Tipos")), TYPES.iter().map(|s| s.to_string()).collect());
    assert_eq!(names_in(&det.join("Unidades")), UNITS.iter().map(|s| s.to_string()).collect());
    assert_eq!(names_in(&det), ["Tipos", "Unidades", "Índice de tipos"].iter().map(|s| s.to_string()).collect());

    // Every wikilink in the whole view resolves; every detail note links
    // back to the index and to its group note.
    let all = snapshot(&kortex_dir);
    let index_target = "Kortex/legado/Detalle/Índice de tipos";
    for (p, bytes) in &all {
        let text = String::from_utf8(bytes.clone()).unwrap();
        for t in wikilinks(&text) {
            assert!(obs.join(format!("{t}.md")).is_file(), "{} -> {t}", p.display());
        }
        let in_detail = p.starts_with(&det) && !p.ends_with("Índice de tipos.md");
        if in_detail {
            let links = wikilinks(&text);
            assert!(links.iter().any(|l| l == index_target), "{}", p.display());
            assert!(links.iter().any(|l| l.starts_with("Kortex/legado/Grupos/")), "{}", p.display());
        }
    }
    let index = env.note("Detalle/Índice de tipos.md");
    assert!(index.contains("  - kortex/mapa"), "{index}");
    assert!(index.contains("[[Kortex/legado/legado|legado]]"), "{index}");
    assert!(index.contains("no describe flujos de ejecución"), "{index}");
    for g in ["Banco", "Facturas", "Herramientas", "Legacy"] {
        assert!(index.contains(&format!("Grupo: [[Kortex/legado/Grupos/{g}|{g}]]")), "{g}: {index}");
    }
    let index_links = wikilinks(&index);
    for n in TYPES {
        assert!(index_links.contains(&format!("Kortex/legado/Detalle/Tipos/{n}")), "{n}");
    }

    // Partial class: both declarations cited; relations with evidence.
    let cuenta = env.note("Detalle/Tipos/Cuenta (Banco.Modelos).md");
    assert!(cuenta.contains("  - kortex/clase"), "{cuenta}");
    assert!(cuenta.contains("- Nombre completo: Banco.Modelos.Cuenta"), "{cuenta}");
    assert!(cuenta.contains(&format!("- {} · parcial", env.cite("Banco/Modelos/Cuenta.cs", "4-8"))), "{cuenta}");
    assert!(cuenta.contains(&format!("- {} · parcial", env.cite("Banco/Modelos/Cuenta.Saldo.cs", "3-7"))), "{cuenta}");
    let t = |n: &str| format!("[[Kortex/legado/Detalle/Tipos/{n}|{n}]]");
    for line in [
        format!("- hereda de {} · {}", t("EntidadBase"), env.cite("Banco/Modelos/Cuenta.cs", "4")),
        format!("- implementa {} · {}", t("IAuditable"), env.cite("Banco/Modelos/Cuenta.cs", "4")),
        format!("- campo {} · {}", t("Movimiento"), env.cite("Banco/Modelos/Cuenta.cs", "6")),
        format!("- propiedad {} · {}", t("Movimiento"), env.cite("Banco/Modelos/Cuenta.Saldo.cs", "6")),
    ] {
        assert!(cuenta.contains(&line), "missing {line:?} in\n{cuenta}");
    }
    assert!(cuenta.contains("[[Kortex/legado/Grupos/Banco|Banco]]"), "{cuenta}");

    // Ambiguous `Cuenta` (two imported namespaces) and SDK types are omitted;
    // a qualified name and a nested type resolve.
    let cajero = env.note("Detalle/Tipos/Cajero.md");
    assert!(cajero.contains(&format!("- campo {} · {}", t("Movimiento"), env.cite("Banco/Servicios/Cajero.cs", "10"))), "{cajero}");
    assert!(cajero.contains(&format!("- crea (new) {} · {}", t("Cajero.Registro"), env.cite("Banco/Servicios/Cajero.cs", "12"))), "{cajero}");
    assert!(!cajero.contains("Cuenta ("), "ambiguous reference must be omitted: {cajero}");
    assert!(!cajero.contains("Dictionary"), "{cajero}");
    let registro = env.note("Detalle/Tipos/Cajero.Registro.md");
    assert!(registro.contains(&format!("- Contenido en: {}", t("Cajero"))), "{registro}");
    assert!(registro.contains(&env.cite("Banco/Servicios/Cajero.cs", "13-13")), "{registro}");
    let other = env.note("Detalle/Tipos/Cuenta (Facturas.Modelos).md");
    assert!(other.contains(&format!("- hereda de {}", t("EntidadBase"))), "{other}");
    assert!(other.contains("[[Kortex/legado/Grupos/Facturas|Facturas]]"), "{other}");
    let iaud = env.note("Detalle/Tipos/IAuditable.md");
    assert!(iaud.contains("  - kortex/tipo") && iaud.contains("Interfaz C#"), "{iaud}");
    let mov = env.note("Detalle/Tipos/Movimiento.md");
    assert!(mov.contains(&env.cite("Banco/Modelos/Movimiento.cs", "3-3")), "{mov}");

    // Delphi: class cited by its declaration line, linked to unit and base.
    let u = |n: &str| format!("[[Kortex/legado/Detalle/Unidades/{n}|{n}]]");
    let factura = env.note("Detalle/Tipos/TFactura.md");
    assert!(factura.contains(&format!("Clase Delphi de la unidad {}", u("Facturacion"))), "{factura}");
    assert!(factura.contains(&env.cite("Legacy/Facturacion.pas", "11")), "{factura}");
    assert!(factura.contains(&format!("- hereda de {} · {}", t("TDocumento"), env.cite("Legacy/Facturacion.pas", "11"))), "{factura}");
    let doc = env.note("Detalle/Tipos/TDocumento.md");
    assert!(doc.contains(&env.cite("Legacy/Facturacion.pas", "9")), "forward declaration on line 7 is skipped: {doc}");
    let unit = env.note("Detalle/Unidades/Facturacion.md");
    assert!(unit.contains("  - kortex/unidad"), "{unit}");
    assert!(unit.contains(&format!("- {} · {}", t("TDocumento"), env.cite("Legacy/Facturacion.pas", "9"))), "{unit}");
    assert!(unit.contains(&format!("- {} · {}", u("Clientes"), env.cite("Legacy/Facturacion.pas", "5"))), "{unit}");
    assert!(unit.contains("Fuera del índice o ambiguas: SysUtils, Comun."), "{unit}");
    assert!(!unit.contains("TFantasma") && !unit.contains("TFalsa") && !unit.contains("TCadena"), "{unit}");
    let clientes = env.note("Detalle/Unidades/Clientes.md");
    assert!(clientes.contains(&format!("- {} · {}", u("Facturacion"), env.cite("Legacy/Clientes.pas", "3"))), "{clientes}");

    // Colors: Kortex groups added after the foreign one, which is kept with
    // every unrelated preference; sizes from --graph-size large.
    let graph: Value = serde_json::from_slice(&fs::read(obs.join(".obsidian/graph.json")).unwrap()).unwrap();
    let queries: Vec<&str> =
        graph["colorGroups"].as_array().unwrap().iter().map(|g| g["query"].as_str().unwrap()).collect();
    assert_eq!(
        queries,
        [
            "path:Apuntes",
            "tag:#kortex/mapa",
            "tag:#kortex/proyecto",
            "tag:#kortex/carpeta",
            "tag:#kortex/clase",
            "tag:#kortex/tipo",
            "tag:#kortex/unidad",
        ]
    );
    let rgbs: BTreeSet<u64> = graph["colorGroups"].as_array().unwrap().iter().map(|g| g["color"]["rgb"].as_u64().unwrap()).collect();
    assert_eq!(rgbs.len(), 7, "distinguishable colors");
    assert_eq!(graph["showTags"], true);
    assert_eq!(graph["repelStrength"], 12);
    assert_eq!(graph["nodeSizeMultiplier"], 2.4);
    assert_eq!(graph["lineSizeMultiplier"], 1.8);

    // Identical rerun: nothing rewritten.
    let before = snapshot(&obs);
    let so = env.ok_build(&["--detail", "types", "--style-graph", "--graph-size", "large"]);
    assert_eq!(so.matches("unchanged Kortex/legado/").count(), 21, "{so}");
    assert!(so.contains("graph style unchanged"), "{so}");
    assert_eq!(snapshot(&obs), before);

    // An edited detail note is preserved and reported as a conflict.
    let edited = format!("{factura}\nMis notas sobre TFactura.\n");
    fs::write(det.join("Tipos/TFactura.md"), &edited).unwrap();
    let out = env.build(&["--detail", "types", "--style-graph", "--graph-size", "large"]);
    assert_eq!(out.status.code(), Some(1));
    let se = String::from_utf8_lossy(&out.stderr);
    assert!(se.contains("TFactura.md already exists with different content"), "{se}");
    assert!(se.contains("the index of vault \"legado\" is up to date"), "{se}");
    assert_eq!(fs::read_to_string(det.join("Tipos/TFactura.md")).unwrap(), edited);
    let mut expected = before.clone();
    expected.insert(det.join("Tipos/TFactura.md"), edited.into_bytes());
    assert_eq!(snapshot(&obs), expected, "nothing else changed");

    // Sources were only read.
    assert_eq!(snapshot(env.src.path()), src_before);
}

/// Dozens of types make dozens of linked nodes.
#[test]
fn many_types_make_many_linked_notes() {
    let env = Env::empty();
    env.put("App/App.csproj", b"<Project />\n");
    env.put("App/Tipo00.cs", b"namespace App { public class Tipo00 { } }\n");
    for i in 1..40 {
        let src = format!(
            "namespace App\n{{\n    public class Tipo{i:02} : Tipo{:02}\n    {{\n        Tipo00 raiz;\n    }}\n}}\n",
            i - 1
        );
        env.put(&format!("App/Tipo{i:02}.cs"), src.as_bytes());
    }
    let so = env.ok_build(&["--detail", "types"]);
    assert!(so.contains("detail: 40 C# types (40 classes), 0 Delphi units, 0 Delphi classes; 78 links"), "{so}");
    let det = env.obsidian().join("Kortex/legado/Detalle");
    assert_eq!(names_in(&det.join("Tipos")).len(), 40);
    assert!(!det.join("Unidades").exists());
    let t39 = env.note("Detalle/Tipos/Tipo39.md");
    assert!(t39.contains("- hereda de [[Kortex/legado/Detalle/Tipos/Tipo38|Tipo38]]"), "{t39}");
    assert!(t39.contains("- campo [[Kortex/legado/Detalle/Tipos/Tipo00|Tipo00]]"), "{t39}");
    // Without --style-graph: detail color groups added, no sizes.
    let graph: Value = serde_json::from_slice(&fs::read(env.obsidian().join(".obsidian/graph.json")).unwrap()).unwrap();
    assert_eq!(graph["colorGroups"].as_array().unwrap().len(), 6, "{graph}");
    assert!(graph.get("nodeSizeMultiplier").is_none(), "{graph}");
}

#[test]
fn detail_requires_code_and_size_requires_style() {
    let env = Env::empty();
    env.put("a.txt", b"hola\n");
    let src = env.src.path().to_str().unwrap().to_string();
    let obs = env.obsidian().to_str().unwrap().to_string();
    let out = env.kortex(&["build", "legado", &src, "--obsidian", &obs, "--detail", "types"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("--code"));
    let out = env.kortex(&["build", "legado", &src, "--obsidian", &obs, "--graph-size", "large"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("--style-graph"));
    assert!(!env.obsidian().exists() && !env.out.path().join("datos").exists());
}
