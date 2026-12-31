use super::*;

fn t(key: &str) -> TypeRef {
    TypeRef {
        key: key.into(),
        display: key.into(),
        char_len: None,
        dims: 0,
    }
}

fn tn(key: &str, n: u64) -> TypeRef {
    TypeRef {
        char_len: Some(n),
        ..t(key)
    }
}

fn arr(key: &str, dims: u8) -> TypeRef {
    TypeRef { dims, ..t(key) }
}

fn cat() -> Catalog {
    Catalog::new(BTreeMap::new())
}

#[test]
fn only_a_char_has_a_usual_length() {
    let usual_len = |t: &TypeRef| match cat().resolve(t) {
        Some(ColumnKind::Varlena { usual_len, .. }) => usual_len,
        other => panic!("{t:?} is a text, not {other:?}"),
    };
    // What pg_column_size says on Postgres 16; char(127) needs a header of 4 bytes, which is aligned.
    assert_eq!(usual_len(&tn("bpchar", 1)), Some(2));
    assert_eq!(usual_len(&tn("bpchar", 3)), Some(4));
    assert_eq!(usual_len(&tn("bpchar", 126)), Some(127));
    assert_eq!(usual_len(&tn("bpchar", 127)), None);
    assert_eq!(usual_len(&t("bpchar")), None);
    assert_eq!(usual_len(&tn("varchar", 3)), None);
}

#[test]
fn arrays_follow_element_alignment() {
    assert_eq!(cat().resolve(&arr("int8", 1)), Some(text(Align::Double)));
    assert_eq!(cat().resolve(&arr("text", 1)), Some(text(Align::Int)));
    assert_eq!(cat().resolve(&arr("float8", 2)), Some(text(Align::Double)));
}

#[test]
fn a_type_over_an_unknown_one_is_unknown() {
    let mut c = cat();
    c.define_range("no_subtype".into(), None);
    c.define_range("odd_subtype".into(), Some(&t("wat_type")));
    // The schema is gone from `app.money`, and the built-in one is another type.
    c.define_domain("money".into(), &t("wat_type"));
    for key in ["wat_type", "_wat_type", "no_subtype", "odd_subtype", "money"] {
        assert_eq!(c.resolve(&t(key)), None, "{key}");
        assert_eq!(c.resolve(&arr(key, 1)), None, "{key}[]");
    }
}

#[test]
fn an_underscore_names_the_array_of_a_type() {
    let mut c = cat();
    c.define_enum("mood".to_string());
    c.define_enum("_own".to_string());
    for (key, kind) in [
        ("_text", text(Align::Int)),
        ("_int8", text(Align::Double)),
        ("_mood", text(Align::Int)),
        ("_own", fixed(4, Align::Int)),
    ] {
        assert_eq!(c.resolve(&t(key)), Some(kind), "{key}");
    }
}

#[test]
fn assume_specs_parse() {
    assert_eq!(
        parse_assume_spec("vector=varlena:d").unwrap(),
        ("vector".to_string(), text(Align::Double))
    );
    assert_eq!(
        parse_assume_spec("Foo=fixed:16:c").unwrap(),
        ("foo".to_string(), fixed(16, Align::Char))
    );
    // The DDL names the type without its schema too, and keeps the case of a quoted name.
    for (spelling, name) in [
        ("ext.Foo", "foo"),
        (" foo ", "foo"),
        ("\"Foo\"", "Foo"),
        ("Ext.\"Foo\"", "Foo"),
    ] {
        let (parsed, _) = parse_assume_spec(&format!("{spelling}=fixed:16:c")).unwrap();
        assert_eq!(parsed, name);
    }
    for (names, align) in [
        (["c", "char"], Align::Char),
        (["s", "short"], Align::Short),
        (["i", "int"], Align::Int),
        (["d", "double"], Align::Double),
    ] {
        for name in names {
            let spec = parse_assume_spec(&format!("x=varlena:{name}"));
            assert_eq!(spec, Ok(("x".to_string(), text(align))));
        }
    }
    for length in [1, 32767] {
        let spec = parse_assume_spec(&format!("x=fixed:{length}:c"));
        assert_eq!(spec, Ok(("x".to_string(), fixed(length, Align::Char))));
    }
    for wrong in [
        "nope",
        "x=varlena:z",
        "x=fixed:banana:c",
        "x=fixed:0:c",
        "x=fixed:32768:c",
    ] {
        assert!(parse_assume_spec(wrong).is_err(), "{wrong}");
    }
}

/// Every builtin entry, asserted against pg_type.dat facts stated independently of the source
/// table: a typo in one arm silently mis-models every layout using that type.
#[test]
fn builtin_table_is_pinned_entry_by_entry() {
    let expectations: &[(&str, ColumnKind)] = &[
        ("bool", fixed(1, Align::Char)),
        ("pgchar", fixed(1, Align::Char)),
        ("int2", fixed(2, Align::Short)),
        ("int4", fixed(4, Align::Int)),
        ("int8", fixed(8, Align::Double)),
        ("float4", fixed(4, Align::Int)),
        ("float8", fixed(8, Align::Double)),
        ("money", fixed(8, Align::Double)),
        ("oid", fixed(4, Align::Int)),
        ("xid", fixed(4, Align::Int)),
        ("cid", fixed(4, Align::Int)),
        ("regclass", fixed(4, Align::Int)),
        ("regcollation", fixed(4, Align::Int)),
        ("regconfig", fixed(4, Align::Int)),
        ("regdictionary", fixed(4, Align::Int)),
        ("regnamespace", fixed(4, Align::Int)),
        ("regoper", fixed(4, Align::Int)),
        ("regoperator", fixed(4, Align::Int)),
        ("regproc", fixed(4, Align::Int)),
        ("regprocedure", fixed(4, Align::Int)),
        ("regrole", fixed(4, Align::Int)),
        ("regtype", fixed(4, Align::Int)),
        ("tid", fixed(6, Align::Short)),
        ("date", fixed(4, Align::Int)),
        ("time", fixed(8, Align::Double)),
        ("timetz", fixed(12, Align::Double)),
        ("timestamp", fixed(8, Align::Double)),
        ("timestamptz", fixed(8, Align::Double)),
        ("interval", fixed(16, Align::Double)),
        ("uuid", fixed(16, Align::Char)),
        ("macaddr", fixed(6, Align::Int)),
        ("macaddr8", fixed(8, Align::Int)),
        ("name", fixed(64, Align::Char)),
        ("point", fixed(16, Align::Double)),
        ("lseg", fixed(32, Align::Double)),
        ("box", fixed(32, Align::Double)),
        ("line", fixed(24, Align::Double)),
        ("circle", fixed(24, Align::Double)),
        ("pg_lsn", fixed(8, Align::Double)),
        ("xid8", fixed(8, Align::Double)),
        ("serial", fixed(4, Align::Int)),
        ("serial4", fixed(4, Align::Int)),
        ("bigserial", fixed(8, Align::Double)),
        ("serial8", fixed(8, Align::Double)),
        ("smallserial", fixed(2, Align::Short)),
        ("serial2", fixed(2, Align::Short)),
        ("box3d", fixed(52, Align::Double)),
        ("numeric", text(Align::Int)),
        ("text", text(Align::Int)),
        ("bytea", text(Align::Int)),
        ("json", text(Align::Int)),
        ("jsonb", text(Align::Int)),
        ("jsonpath", text(Align::Int)),
        ("refcursor", text(Align::Int)),
        ("int2vector", text(Align::Int)),
        ("oidvector", text(Align::Int)),
        ("xml", text(Align::Int)),
        ("inet", text(Align::Int)),
        ("cidr", text(Align::Int)),
        ("bit", text(Align::Int)),
        ("varbit", text(Align::Int)),
        ("varchar", text(Align::Int)),
        ("bpchar", text(Align::Int)),
        ("tsvector", text(Align::Int)),
        ("tsquery", text(Align::Int)),
        ("int4range", text(Align::Int)),
        ("numrange", text(Align::Int)),
        ("daterange", text(Align::Int)),
        ("int4multirange", text(Align::Int)),
        ("nummultirange", text(Align::Int)),
        ("datemultirange", text(Align::Int)),
        ("int8range", text(Align::Double)),
        ("tsrange", text(Align::Double)),
        ("tstzrange", text(Align::Double)),
        ("int8multirange", text(Align::Double)),
        ("tsmultirange", text(Align::Double)),
        ("tstzmultirange", text(Align::Double)),
        ("path", text(Align::Double)),
        ("polygon", text(Align::Double)),
        ("pg_snapshot", text(Align::Double)),
        ("txid_snapshot", text(Align::Double)),
        ("citext", text(Align::Int)),
        ("hstore", text(Align::Int)),
        ("vector", text(Align::Int)),
        ("halfvec", text(Align::Int)),
        ("sparsevec", text(Align::Int)),
        ("ltree", text(Align::Int)),
        ("lquery", text(Align::Int)),
        ("ltxtquery", text(Align::Int)),
        ("geometry", text(Align::Double)),
        ("geography", text(Align::Double)),
        ("cube", text(Align::Double)),
    ];
    for (key, expected) in expectations {
        assert_eq!(cat().resolve(&t(key)), Some(*expected), "{key}");
    }
}

#[test]
fn assume_map_overrides_builtin() {
    let assume = [("citext", text(Align::Int)), ("vector", fixed(16, Align::Double))];
    let c = Catalog::new(assume.map(|(name, kind)| (name.to_string(), kind)).into());
    for (name, kind) in assume {
        assert_eq!(c.resolve(&t(name)), Some(kind), "{name}");
    }
}

#[test]
fn session_types() {
    let mut c = cat();
    c.define_enum("status".into());
    c.define_composite("pair".into());
    c.define_range("bigrange".into(), Some(&t("int8")));
    c.define_range("textrange".into(), Some(&t("text")));
    c.define_domain("code".into(), &tn("bpchar", 3));
    assert_eq!(c.resolve(&t("status")), Some(fixed(4, Align::Int)));
    assert_eq!(c.resolve(&arr("status", 1)), Some(text(Align::Int)));
    assert_eq!(c.resolve(&t("pair")), Some(text(Align::Double)));
    assert_eq!(c.resolve(&t("bigrange")), Some(text(Align::Double)));
    assert_eq!(c.resolve(&t("textrange")), Some(text(Align::Int)));
    let char_3 = ColumnKind::Varlena {
        align: Align::Int,
        usual_len: Some(4),
    };
    assert_eq!(c.resolve(&t("code")), Some(char_3));
    c.drop_type("status");
    assert_eq!(c.resolve(&t("status")), None);
}
