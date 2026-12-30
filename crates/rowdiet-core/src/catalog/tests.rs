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
        key: key.into(),
        display: format!("{key}({n})"),
        char_len: Some(n),
        dims: 0,
    }
}

fn arr(key: &str, dims: u8) -> TypeRef {
    TypeRef {
        key: key.into(),
        display: format!("{key}[]"),
        char_len: None,
        dims,
    }
}

fn cat() -> Catalog {
    Catalog::new(BTreeMap::new())
}

#[test]
fn verified_builtins() {
    assert_eq!(
        cat().resolve(&t("uuid")).kind,
        ColumnKind::Fixed {
            len: 16,
            align: Align::Char
        }
    );
    assert_eq!(
        cat().resolve(&t("int8")).kind,
        ColumnKind::Fixed {
            len: 8,
            align: Align::Double
        }
    );
    assert_eq!(
        cat().resolve(&t("bool")).kind,
        ColumnKind::Fixed {
            len: 1,
            align: Align::Char
        }
    );
    assert_eq!(
        cat().resolve(&t("numeric")).kind,
        ColumnKind::Varlena {
            align: Align::Int,
            usual_len: None
        }
    );
    assert!(cat().resolve(&t("inet")).known);
    assert!(!cat().resolve(&t("inet")).kind.is_fixed());
}

#[test]
fn only_a_char_has_a_usual_length() {
    let usual_len = |t: &TypeRef| match cat().resolve(t).kind {
        ColumnKind::Varlena { usual_len, .. } => usual_len,
        ColumnKind::Fixed { .. } => panic!("{t:?} is a text"),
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
fn quoted_char_byte_type() {
    assert_eq!(
        cat().resolve(&t("pgchar")).kind,
        ColumnKind::Fixed {
            len: 1,
            align: Align::Char
        }
    );
}

#[test]
fn arrays_follow_element_alignment() {
    assert_eq!(
        cat().resolve(&arr("int8", 1)).kind,
        ColumnKind::Varlena {
            align: Align::Double,
            usual_len: None
        }
    );
    assert_eq!(
        cat().resolve(&arr("text", 1)).kind,
        ColumnKind::Varlena {
            align: Align::Int,
            usual_len: None
        }
    );
    assert_eq!(
        cat().resolve(&arr("float8", 2)).kind,
        ColumnKind::Varlena {
            align: Align::Double,
            usual_len: None
        }
    );
    let unknown_elem = cat().resolve(&arr("nope", 1));
    assert_eq!(
        unknown_elem.kind,
        ColumnKind::Varlena {
            align: Align::Double,
            usual_len: None
        }
    );
    assert!(!unknown_elem.known);
}

#[test]
fn serial_implies_not_null() {
    let r = cat().resolve(&t("bigserial"));
    assert_eq!(
        r.kind,
        ColumnKind::Fixed {
            len: 8,
            align: Align::Double
        }
    );
    assert!(r.implicit_not_null);
    assert!(cat().resolve(&t("serial")).implicit_not_null);
    assert!(!cat().resolve(&t("int4")).implicit_not_null);
}

#[test]
fn an_unknown_type_may_need_any_alignment() {
    let mut c = cat();
    c.define_range("no_subtype".into(), None);
    c.define_range("odd_subtype".into(), Some(&t("wat_type")));
    for key in ["wat_type", "no_subtype", "odd_subtype"] {
        let r = c.resolve(&t(key));
        assert_eq!(r.kind, UNKNOWN, "{key}");
        assert!(!r.known, "{key}");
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
        (
            "_own",
            ColumnKind::Fixed {
                len: 4,
                align: Align::Int,
            },
        ),
    ] {
        let resolved = c.resolve(&t(key));
        assert_eq!((resolved.kind, resolved.known), (kind, true), "{key}");
    }
    let unknown = c.resolve(&t("_wat"));
    assert_eq!((unknown.kind, unknown.known), (UNKNOWN, false));
}

#[test]
fn assume_specs_parse() {
    assert_eq!(
        parse_assume_spec("vector=varlena:d").unwrap(),
        ("vector".to_string(), AssumedKind::Varlena { align: Align::Double })
    );
    assert_eq!(
        parse_assume_spec("Foo=fixed:16:c").unwrap(),
        (
            "foo".to_string(),
            AssumedKind::Fixed {
                len: 16,
                align: Align::Char
            }
        )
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
            assert_eq!(spec, Ok(("x".to_string(), AssumedKind::Varlena { align })));
        }
    }
    assert!(parse_assume_spec("nope").is_err());
    assert!(parse_assume_spec("x=fixed:banana:c").is_err());
    assert!(parse_assume_spec("x=varlena:z").is_err());
}

#[test]
fn curated_extension_types_are_verified() {
    for key in [
        "citext",
        "hstore",
        "vector",
        "halfvec",
        "sparsevec",
        "ltree",
        "lquery",
        "ltxtquery",
    ] {
        let r = cat().resolve(&t(key));
        assert_eq!(
            r.kind,
            ColumnKind::Varlena {
                align: Align::Int,
                usual_len: None
            },
            "{key}"
        );
        assert!(r.known, "{key}");
    }
    for key in ["geometry", "geography", "cube"] {
        let r = cat().resolve(&t(key));
        assert_eq!(
            r.kind,
            ColumnKind::Varlena {
                align: Align::Double,
                usual_len: None
            },
            "{key}"
        );
        assert!(r.known, "{key}");
    }
    let box3d = cat().resolve(&t("box3d"));
    assert_eq!(
        box3d.kind,
        ColumnKind::Fixed {
            len: 52,
            align: Align::Double
        }
    );
}

/// Every builtin entry, asserted against pg_type.dat facts stated independently of the source
/// table. The catalog is vendored data: a typo in one arm silently mis-models every layout
/// using that type, and no other test necessarily touches the entry (mutation testing found
/// exactly that — deleted arms for money/date/interval/… survived the suite).
#[test]
fn builtin_table_is_pinned_entry_by_entry() {
    let fixed = |len, align| ColumnKind::Fixed { len, align };
    let varlena = |align| ColumnKind::Varlena { align, usual_len: None };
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
        ("numeric", varlena(Align::Int)),
        ("text", varlena(Align::Int)),
        ("bytea", varlena(Align::Int)),
        ("json", varlena(Align::Int)),
        ("jsonb", varlena(Align::Int)),
        ("jsonpath", varlena(Align::Int)),
        ("refcursor", varlena(Align::Int)),
        ("int2vector", varlena(Align::Int)),
        ("oidvector", varlena(Align::Int)),
        ("xml", varlena(Align::Int)),
        ("inet", varlena(Align::Int)),
        ("cidr", varlena(Align::Int)),
        ("bit", varlena(Align::Int)),
        ("varbit", varlena(Align::Int)),
        ("varchar", varlena(Align::Int)),
        ("bpchar", varlena(Align::Int)),
        ("tsvector", varlena(Align::Int)),
        ("tsquery", varlena(Align::Int)),
        ("int4range", varlena(Align::Int)),
        ("numrange", varlena(Align::Int)),
        ("daterange", varlena(Align::Int)),
        ("int4multirange", varlena(Align::Int)),
        ("nummultirange", varlena(Align::Int)),
        ("datemultirange", varlena(Align::Int)),
        ("int8range", varlena(Align::Double)),
        ("tsrange", varlena(Align::Double)),
        ("tstzrange", varlena(Align::Double)),
        ("int8multirange", varlena(Align::Double)),
        ("tsmultirange", varlena(Align::Double)),
        ("tstzmultirange", varlena(Align::Double)),
        ("path", varlena(Align::Double)),
        ("polygon", varlena(Align::Double)),
        ("pg_snapshot", varlena(Align::Double)),
        ("txid_snapshot", varlena(Align::Double)),
        ("citext", varlena(Align::Int)),
        ("hstore", varlena(Align::Int)),
        ("vector", varlena(Align::Int)),
        ("halfvec", varlena(Align::Int)),
        ("sparsevec", varlena(Align::Int)),
        ("ltree", varlena(Align::Int)),
        ("lquery", varlena(Align::Int)),
        ("ltxtquery", varlena(Align::Int)),
        ("geometry", varlena(Align::Double)),
        ("geography", varlena(Align::Double)),
        ("cube", varlena(Align::Double)),
    ];
    for (key, expected) in expectations {
        let resolved = cat().resolve(&t(key));
        assert_eq!(resolved.kind, *expected, "{key}");
        assert!(resolved.known, "{key}");
        let serial_family = key.contains("serial");
        assert_eq!(resolved.implicit_not_null, serial_family, "{key}");
    }
}

#[test]
fn assume_map_overrides_builtin() {
    let mut assume = BTreeMap::new();
    assume.insert("citext".to_string(), AssumedKind::Varlena { align: Align::Int });
    assume.insert(
        "vector".to_string(),
        AssumedKind::Fixed {
            len: 16,
            align: Align::Double,
        },
    );
    let c = Catalog::new(assume);
    assert!(c.resolve(&t("citext")).known);
    assert_eq!(
        c.resolve(&t("vector")).kind,
        ColumnKind::Fixed {
            len: 16,
            align: Align::Double
        }
    );
}

#[test]
fn session_types() {
    let mut c = cat();
    c.define_enum("status".into());
    assert_eq!(
        c.resolve(&t("status")).kind,
        ColumnKind::Fixed {
            len: 4,
            align: Align::Int
        }
    );
    assert!(c.resolve(&t("status")).known);
    c.define_composite("pair".into());
    assert_eq!(
        c.resolve(&t("pair")).kind,
        ColumnKind::Varlena {
            align: Align::Double,
            usual_len: None
        }
    );
    assert!(c.resolve(&t("pair")).known);
    c.define_range("bigrange".into(), Some(&t("int8")));
    assert_eq!(
        c.resolve(&t("bigrange")).kind,
        ColumnKind::Varlena {
            align: Align::Double,
            usual_len: None
        }
    );
    c.define_range("textrange".into(), Some(&t("text")));
    assert_eq!(
        c.resolve(&t("textrange")).kind,
        ColumnKind::Varlena {
            align: Align::Int,
            usual_len: None
        }
    );
    c.define_domain("code".into(), &tn("bpchar", 3));
    assert_eq!(
        c.resolve(&t("code")).kind,
        ColumnKind::Varlena {
            align: Align::Int,
            usual_len: Some(4)
        }
    );
    c.drop_type("status");
    assert!(!c.resolve(&t("status")).known);
}

#[test]
fn enum_array_is_int_aligned_varlena() {
    let mut c = cat();
    c.define_enum("status".into());
    assert_eq!(
        c.resolve(&arr("status", 1)).kind,
        ColumnKind::Varlena {
            align: Align::Int,
            usual_len: None
        }
    );
    assert!(c.resolve(&arr("status", 1)).known);
}
