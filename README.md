# rowdiet: a column order linter for Postgres migrations

[![crates.io](https://img.shields.io/crates/v/rowdiet.svg)](https://crates.io/crates/rowdiet) [![docs.rs](https://img.shields.io/docsrs/rowdiet-core)](https://docs.rs/rowdiet-core) [![CI](https://github.com/rowdiet/rowdiet/actions/workflows/ci.yml/badge.svg)](https://github.com/rowdiet/rowdiet/actions/workflows/ci.yml)

Postgres stores the columns of a row in the order of the table definition. It pads them, so that each
value starts at an offset that suits its type ([storage layout][pgstorage]).

```sql
CREATE TABLE payment (
    refunded boolean NOT NULL,
    amount bigint NOT NULL,
    disputed boolean NOT NULL,
    account_id bigint NOT NULL
);
```

A `bigint` starts at a multiple of 8, so each `boolean` takes 8 bytes here, and the four values take 32.
With both booleans in front they take 24. The order is free to change until the migration has run in
production. After that, a new order is a [rewrite of the table][colpos].

rowdiet reads your migration files, without a database, and names the columns to move:

```
$ rowdiet db/migration
db/migration/V2__create_payment.sql:1: payment wastes about 8 bytes per row
    fix: move disputed above amount
db/migration/V3__account_limits.sql:1: the columns added to account waste about 4 bytes per row
    fix: move login_count above credit_limit

2 findings
Postgres pads columns to align them, so their order changes the size of the rows (https://rowdiet.dev). Reordering is free until the migration has run in production.
To keep an order, add a comment to the statement: -- rowdiet:ignore <reason>
If these migrations have run in production already, leave them out: --after 3
If no migration after 1 has run in production, let rowdiet make the edits: --fix --after 1
If one has, give the newest version that has run instead of 1.
```

Try it in your browser at [rowdiet.dev](https://rowdiet.dev). The page runs the same engine as
WebAssembly, and your SQL never leaves it.

## Install

```sh
cargo install rowdiet
```

The build needs Rust 1.88, a C compiler and libclang (`libclang-dev` on Debian and Ubuntu), because
rowdiet reads SQL with the grammar of PostgreSQL 17 ([libpg_query][pg_query]).

For Gradle and Maven there is [rowdiet-jvm](https://github.com/rowdiet/rowdiet-jvm).

## Use it

```sh
rowdiet db/migration --after 133
```

`--after` names the newest migration that has run in production on the day you start. rowdiet reads the
older files to learn the tables, and checks what the later ones add. You set it once. A new project does not
need it.

- The version of a file is the number at the start of its name, or of the name of its folder:
  `V133__x.sql`, `0133_x.sql`, `20260131120000_x/migration.sql`. `--after` also takes a file name.
- A version past your newest migration is an error, so you notice a typo.
- All files with that very version count as old, and so do files without a version, such as repeatable
  migrations. A migration with an older version that you merge later counts as old, too.
- One run checks one sequence of versions, and a table name stands for one table in it. If two services
  count on their own, give each one its own run with its own `--after`.

The exit code is 0 when no column should move, even if there are warnings. It is 1 when columns should move,
and 2 when the check cannot run, for example because a folder holds no SQL files.

In GitHub Actions the findings appear next to the migration in the pull request:

```yaml
- run: cargo install rowdiet
- run: rowdiet db/migration --after 133
```

GitHub shows the first ten of them there, and the log has all.

### Let rowdiet move the columns

```
$ rowdiet db/migration --after 140 --fix
fixed db/migration/V141__create_payment.sql:1: move disputed above amount
Code in other places that uses these columns by position (INSERT without column names, SELECT *) needs the new order.
ok: 1 new table in 1 migration after 140
```

`--fix` makes the edits in your files. It changes only the order of the columns. A comment beside a column or
directly above it moves along.

A migration that has run must not change. So give `--after` the newest version that has run in production, even if
your daily check starts at an older one. If no migration has run yet, write `--after none`. The report of a check
proposes the options for its findings. You can add them to the same command, because the last `--after` counts.

You can also name single files, and then `--after` is optional. rowdiet sees only these files, so it can miss SQL in the
others that uses the columns by position.

Some edits are left to you, and the report still names them. SQL in your files can use the columns by position, a
comment or a comma can be in the way, or several statements or a `DO` block can add the columns.

If your tool keeps checksums of the files, renew them after the edit, for example with `atlas migrate hash`. Flyway
keeps them in the database. Run `flyway repair` where the migration has run already, such as on a laptop or on staging.
The table there keeps its old order.

### Write columns in a good order

In a new table, put the types of a fixed size first, and start with those that align to 8 bytes: `bigint`,
`timestamptz`, `double precision`. Then come those that align to 4, such as `integer`, `date` and enums, and then
`smallint`. All the others follow, such as `text`, `numeric` and `boolean`, and the rare `timetz` and `macaddr`.
A `uuid` can stand anywhere.

Columns that you add to an existing table go the other way round, with `bigint` last.

Columns in this order have no finding. The rule also fits into the instructions for a coding agent.

### Keep an order

Add a comment to the statement: above it, inside it, or behind its semicolon. The same comment silences a
warning.

```sql
-- rowdiet:ignore the export job reads these columns by position
CREATE TABLE export_line (
```

### A migration ran although it had a finding

Leave the file as it is, because tools such as Flyway compare its checksum. Move `--after` to its
version. The same goes for a warning.

### More options

```sh
rowdiet - < schema.sql                                  # read standard input
rowdiet db/migration --format json                      # everything rowdiet knows, for scripts
rowdiet db/migration --assume-type ean13=fixed:8:d      # describe a type that rowdiet does not know
cargo rowdiet db/migration                              # the same tool as a cargo subcommand
```

Postgres knows the numbers for `--assume-type`: `SELECT typlen, typalign FROM pg_type WHERE typname = 'ean13'`.
A `typlen` of -1 means `varlena`, as in `NAME=varlena:i`.

## What it checks

- **New tables**, as they stand at the end of the file that creates them.
- **Columns added to an existing table.** Postgres puts them at the end of the row, in the order in which
  they are added, so rowdiet orders them among themselves.

Both also count inside a `DO` block, unless the block builds its SQL from strings. A later migration can
settle a finding, for example with a column that fills the gap. It never makes an older migration fail. A later
file that only drops the table or its columns settles nothing, because it can be one that undoes a migration.

**The number** is what the edit saves in a typical row. In such a row every column has a value, and the
texts are short, with all kinds of lengths. Postgres fills each row up to a multiple of 8 bytes, and this
space is part of the number. Rows with long texts or many NULLs usually save less.

**The fix** moves few columns and makes no row larger, whatever its values are. This holds for the table as
your files leave it, with [one exception][exception] for rows of about 2 kB and more. Columns of variable
length keep their order among themselves, because the best one depends on the data. Below 3 bytes per row
rowdiet stays quiet.

Some SQL uses columns by position, for example `INSERT INTO t VALUES (…)`, or a function with `SELECT *`. If your
files have such SQL for these columns, the fix [names the places][positions], so that you can check them. `--fix`
leaves this edit to you.

The [design notes][design] have the proof and the measurements.

## In a test

```rust
#[test]
fn migrations_waste_no_space() {
    let config = rowdiet_core::Config {
        after: Some("133".parse().unwrap()),
        ..Default::default()
    };
    let analysis = rowdiet_core::fs::analyze_dir("migrations", &config).unwrap();
    assert!(analysis.is_clean(), "{analysis}");
}
```

A passing test hides warnings, so `is_clean` is also false when rowdiet cannot read a table or does not know
a type. To accept a warning, add `-- rowdiet:ignore <reason>` to the statement, or describe the type in
`Config::assume`.

Like the command, `rowdiet-core` needs a C compiler and libclang. For WebAssembly, build it for
`wasm32-wasip1` with [this recipe](https://github.com/rowdiet/rowdiet/blob/main/wasm/README.md).

## Limits

- rowdiet assumes 64-bit Postgres.
- A `CREATE TABLE` or `ALTER TABLE` that rowdiet cannot read gives a warning, and the check goes on
  without it. Placeholders such as `${schema}` and `{{ .Name }}` make a statement unreadable.
- A type that the migrations do not define, and that rowdiet does not know, counts as text. A warning says
  so, and `--assume-type` describes the type.
- Some tables take their columns from elsewhere: a partition, a copy made with `LIKE`, a child table
  (`INHERITS`), a typed table (`OF`), and a table made from a query. rowdiet checks only the columns that
  later files add to them.
- rowdiet leaves out what undoes a migration: the half of a file behind a mark such as `-- +goose Down` or
  `-- Down Migration`, and files such as `1_x.down.sql`, `1_x_rollback.sql` or `rollback/1_x.sql`. If your
  tool writes it in another way, pass only the files that run forward.
- rowdiet does not follow `SET search_path`. A table without a schema counts as one in `public`.
- rowdiet does not see what a function changes when a migration calls it.
- All changesets of a Liquibase file count as one migration. So `--fix` edits them all, also those that have run.
- rowdiet does not follow a link to a folder, unless you name the link itself.
- A dump such as `structure.sql` has no versions. Each run checks all of its tables, the old ones too.

## Upgrade from 0.1

- **Start.** Set `--after` to your newest version and delete the baseline file. `--baseline`,
  `--update-baseline` and `--accept` are gone. Services that count their versions on their own need one run each.
  A dump has no versions, so its old tables cannot be left out yet.
- **Exit code.** Each finding gives exit code 1. `--fail-over` and `--fail-on-degraded` are gone, and no
  option replaces a limit in bytes. A table that rowdiet cannot read gives a warning.
- **Report.** It names the edit, so `--suggest`, `--rows` and the list of all tables are gone. In GitHub
  Actions the annotations need no `--format github`, and the notices and the job summary are gone.
- **Ignored tables.** A `rowdiet:ignore` at a `CREATE TABLE` covers that statement. A later `ALTER TABLE`
  needs its own.
- **Parser.** rowdiet always reads SQL with the grammar of PostgreSQL, so `--parser` is gone.
- **JSON.** `analysis.findings` replaces `gate` and `gate_exceeded`. The numbers of bytes can be fractions,
  because they describe a typical row. `padding` includes the space at the end of the row, and
  `avoidable_bytes_per_row` is 0 below 3 bytes. `gaps` has the padding in front of each column and at the end,
  for the written and for the suggested order, and replaces `pad_before`. `header` replaces `dropped_columns`.
  `warning` says whether the report prints a note. `type_display` has the names that the grammar of PostgreSQL
  gives, such as `int8`. The `name` of a table leaves out the schema `public`. `altered_in`, `any_nullable`,
  `assumed_types`, `fail_over`, `known_type`, `layout_signature`, `offset` and `proven_short` are gone, and so
  are the notes `alter_skipped_table`, `empty_scan` and `unused_ignore_marker`.
- **WebAssembly module.** The output is no JSON object but four texts with a NUL byte between them: the result
  in one word, the finished report, the workflow commands, and the JSON of the command. An error has only the
  first two. An unknown key in the input is an error. `rowdiet_free` is gone, because each instance is for one
  call, and there is only one module, so `rowdiet-wasm-sqlparser` is gone too.
- **Library.** `analysis.findings` replaces `worst_avoidable()` and `gated_tables()`. `analyze_sources`
  returns a `Result`, and `analyze_dir` fails on a folder without SQL files. The grammar of PostgreSQL is the
  only parser, so `ParserBackend` is gone, and each build needs a C compiler and libclang. The features
  `pg-exact`, `fs` and `serde` are gone, because everything is always there. `Config::assume` takes what
  `parse_assume_spec` returns, a `ColumnKind`, and `AssumedKind` is gone.

## Other tools

[A comparison][comparison] lists the other tools that look at column order, and what each of them covers.

## License

MIT OR Apache-2.0.

[design]: https://github.com/rowdiet/rowdiet/blob/main/docs/design.md
[exception]: https://github.com/rowdiet/rowdiet/blob/main/docs/design.md#the-exception
[positions]: https://github.com/rowdiet/rowdiet/blob/main/docs/design.md#uses-by-position
[comparison]: https://github.com/rowdiet/rowdiet/blob/main/docs/comparison.md
[pgstorage]: https://www.postgresql.org/docs/current/storage-page-layout.html
[colpos]: https://wiki.postgresql.org/wiki/Alter_column_position
[pg_query]: https://github.com/pganalyze/libpg_query
