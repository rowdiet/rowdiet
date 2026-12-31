//! Type resolution: name → (typlen, typalign) storage class. Resolution order: types defined in
//! the analyzed migration set (exact, by replaying DDL), then user-supplied assumptions, then the
//! vendored built-in table. An unknown name is flagged, and counts as [`UNKNOWN`].

use crate::Error;
use crate::extract::written_name;
use crate::layout::{Align, ColumnKind};
use std::collections::BTreeMap;

/// Text with the widest alignment. It adds no padding to a typical row, and no column moves across it
/// that could make a row larger if the type needs that alignment.
pub(crate) const UNKNOWN: ColumnKind = text(Align::Double);

const fn fixed(len: u64, align: Align) -> ColumnKind {
    ColumnKind::Fixed { len, align }
}

/// A type whose values can have any length.
const fn text(align: Align) -> ColumnKind {
    ColumnKind::Varlena { align, usual_len: None }
}

/// A type name as extracted from DDL: normalized lookup key, original display text, character
/// typmod (varchar(n)/char(n)) and array dimensionality.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeRef {
    /// Normalized lookup key: unquoted names lowercased, qualification stripped to the last
    /// component (the catalog is unqualified).
    pub key: String,
    /// The full spelling as written, for reports.
    pub display: String,
    /// The first number in parentheses, which is the length of a `char(n)`.
    pub char_len: Option<u64>,
    /// `[]` depth as written (0 = scalar); any nonzero value resolves as one array varlena —
    /// Postgres arrays share a single representation regardless of declared dimensionality.
    pub dims: u8,
}

/// The resolver for one analysis run. Lookup layers, first hit wins: session-defined types
/// (replayed `CREATE TYPE` DDL), then user assumptions, then the vendored built-in table.
#[derive(Debug)]
pub struct Catalog {
    assume: BTreeMap<String, ColumnKind>,
    /// None for a type that rests on an unknown one.
    session: BTreeMap<String, Option<ColumnKind>>,
}

impl Catalog {
    /// A catalog with no session-defined types yet; `assume` seeds the user layer.
    pub fn new(assume: BTreeMap<String, ColumnKind>) -> Self {
        Self {
            assume,
            session: BTreeMap::new(),
        }
    }

    /// `CREATE TYPE .. AS ENUM`: an enum value occupies four bytes on disk (typecmds.c DefineEnum).
    pub fn define_enum(&mut self, key: String) {
        self.session.insert(key, Some(fixed(4, Align::Int)));
    }

    /// `CREATE TYPE .. AS (..)`: composite columns are varlena, double-aligned.
    pub fn define_composite(&mut self, key: String) {
        self.session.insert(key, Some(text(Align::Double)));
    }

    /// `CREATE TYPE .. AS RANGE (SUBTYPE = ..)`
    pub fn define_range(&mut self, key: String, subtype: Option<&TypeRef>) {
        let subtype = subtype.and_then(|subtype| self.resolve(subtype));
        self.session.insert(key, subtype.map(array_or_range));
    }

    /// `CREATE DOMAIN .. AS base`: inherits the base type's storage verbatim (DefineDomain).
    pub fn define_domain(&mut self, key: String, base: &TypeRef) {
        self.session.insert(key, self.resolve(base));
    }

    /// `DROP TYPE`: forgets a session definition. Names not session-defined (assumed or
    /// built-in) are unaffected.
    pub fn drop_type(&mut self, key: &str) {
        self.session.remove(key);
    }

    /// `ALTER TYPE old RENAME TO new`: moves a session-defined type; a rename of a type created
    /// outside the analyzed set is a no-op (the new name stays unresolvable, as before).
    pub fn rename_type(&mut self, old: &str, new: String) {
        if let Some(entry) = self.session.remove(old) {
            self.session.insert(new, entry);
        }
    }

    /// The storage class of a type, or None when nothing describes it.
    pub fn resolve(&self, t: &TypeRef) -> Option<ColumnKind> {
        if t.dims > 0 {
            return self.scalar(&t.key, None).map(array_or_range);
        }
        // Postgres names the type of `text[]` `_text`.
        let array = || self.scalar(t.key.strip_prefix('_')?, None).map(array_or_range);
        self.scalar(&t.key, t.char_len).or_else(array)
    }

    fn scalar(&self, key: &str, char_len: Option<u64>) -> Option<ColumnKind> {
        match (self.session.get(key), self.assume.get(key)) {
            (Some(Some(kind)), _) | (_, Some(kind)) => Some(*kind),
            (Some(None), None) => None,
            (None, None) => builtin(key, char_len),
        }
    }
}

/// Parse a `NAME=varlena:ALIGN` / `NAME=fixed:LEN:ALIGN` assumption spec (align c|s|i|d). The name is
/// read as in the DDL: a schema in front of it is dropped, and only quotes keep its upper case. Shared
/// by the CLI `--assume-type` flag, the wasm module's JSON config, and callers that fill
/// [`Config::assume`](crate::Config::assume).
///
/// # Errors
///
/// What is wrong with the spec.
pub fn parse_assume_spec(spec: &str) -> Result<(String, ColumnKind), Error> {
    let wrong = |what: &str| Error(format!("assume-type `{spec}`: {what}"));
    let align = |name: &str| match name {
        "c" | "char" => Ok(Align::Char),
        "s" | "short" => Ok(Align::Short),
        "i" | "int" => Ok(Align::Int),
        "d" | "double" => Ok(Align::Double),
        _ => Err(wrong("the alignment must be c, s, i or d")),
    };
    let usage = || wrong("expected NAME=varlena:ALIGN or NAME=fixed:LEN:ALIGN");
    let (name, storage) = spec.split_once('=').ok_or_else(usage)?;
    let kind = match storage.split(':').collect::<Vec<_>>().as_slice() {
        ["varlena", name] => text(align(name)?),
        ["fixed", len, name] => {
            // pg_type.typlen is an int2, and a huge value would overflow the offset walk.
            let len = len.parse().ok().filter(|len| (1..=32767).contains(len));
            fixed(len.ok_or_else(|| wrong("the length must be 1 to 32767"))?, align(name)?)
        }
        _ => return Err(usage()),
    };
    let name = written_name(name.trim()).key;
    Ok((name.rsplit('.').next().unwrap_or(&name).to_string(), kind))
}

/// The storage of an array by its element, or of a range by its subtype: d iff that one is d-aligned, else i
/// (typecmds.c).
fn array_or_range(of: ColumnKind) -> ColumnKind {
    match of.align() {
        Align::Double => text(Align::Double),
        _ => text(Align::Int),
    }
}

fn builtin(key: &str, char_len: Option<u64>) -> Option<ColumnKind> {
    let fixed = |len, align| Some(fixed(len, align));
    let varlena = |align| Some(text(align));
    match key {
        // Verified against pg_type.dat (64-bit, MAXALIGN 8).
        "bool" => fixed(1, Align::Char),
        // The quoted one-byte "char" type; extract maps `"char"` to this key.
        "pgchar" => fixed(1, Align::Char),
        "int2" => fixed(2, Align::Short),
        "int4" => fixed(4, Align::Int),
        "int8" => fixed(8, Align::Double),
        "float4" => fixed(4, Align::Int),
        "float8" => fixed(8, Align::Double),
        "money" => fixed(8, Align::Double),
        "oid" | "xid" | "cid" | "regclass" | "regcollation" | "regconfig" | "regdictionary" | "regnamespace"
        | "regoper" | "regoperator" | "regproc" | "regprocedure" | "regrole" | "regtype" => fixed(4, Align::Int),
        "date" => fixed(4, Align::Int),
        "time" => fixed(8, Align::Double),
        "timetz" => fixed(12, Align::Double),
        "timestamp" | "timestamptz" => fixed(8, Align::Double),
        "interval" => fixed(16, Align::Double),
        "uuid" => fixed(16, Align::Char),
        "macaddr" => fixed(6, Align::Int),
        "macaddr8" => fixed(8, Align::Int),
        "name" => fixed(64, Align::Char),
        "point" => fixed(16, Align::Double),
        "tid" => fixed(6, Align::Short),
        "numeric" | "text" | "varchar" | "bytea" | "json" | "jsonb" | "jsonpath" | "xml" | "inet" | "cidr" | "bit"
        | "varbit" | "refcursor" | "int2vector" | "oidvector" => varlena(Align::Int),
        // Filled up with blanks to n characters, behind a 1-byte header as long as n is at most 126.
        "bpchar" => Some(ColumnKind::Varlena {
            align: Align::Int,
            usual_len: char_len.filter(|&n| n <= 126).map(|n| n + 1),
        }),
        "lseg" | "box" => fixed(32, Align::Double),
        "line" | "circle" => fixed(24, Align::Double),
        "pg_lsn" | "xid8" => fixed(8, Align::Double),
        "path" | "polygon" | "pg_snapshot" | "txid_snapshot" => varlena(Align::Double),
        "tsvector" | "tsquery" => varlena(Align::Int),
        "int4range" | "numrange" | "daterange" | "int4multirange" | "nummultirange" | "datemultirange" => {
            varlena(Align::Int)
        }
        "int8range" | "tsrange" | "tstzrange" | "int8multirange" | "tsmultirange" | "tstzmultirange" => {
            varlena(Align::Double)
        }
        "serial" | "serial4" => fixed(4, Align::Int),
        "bigserial" | "serial8" => fixed(8, Align::Double),
        "smallserial" | "serial2" => fixed(2, Align::Short),
        // Curated extension types, verified against their CREATE TYPE definitions (pgvector
        // sql/vector.sql; contrib citext/hstore/ltree; contrib cube; PostGIS postgis.sql.in and
        // geography.sql.in). The first group declares no ALIGNMENT and takes CREATE TYPE's int4
        // default, the second declares `alignment = double`.
        "citext" | "hstore" | "vector" | "halfvec" | "sparsevec" | "ltree" | "lquery" | "ltxtquery" => {
            varlena(Align::Int)
        }
        "geometry" | "geography" | "cube" => varlena(Align::Double),
        // PostGIS.
        "box3d" => fixed(52, Align::Double),
        _ => None,
    }
}

#[cfg(test)]
mod tests;
