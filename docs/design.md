# Design notes

The decisions behind rowdiet, and the reasons that a change should keep in mind.

## Pipeline

```
series  →  split  →  extract  →  fold  →  layout  →  report  →  render
```

- `series.rs` puts the files in the order of their versions, and leaves out those that undo a migration.
- `split.rs` cuts a file into statements. It knows the quoting rules of Postgres (dollar quotes with
  tags, backslash escapes in `E''` strings, doubled quotes, nested block comments), so it finds the
  semicolons that end a statement, the line where each one starts, and its ignore comment. It never fails.
- `extract_pgq.rs` turns a statement into `DdlOp`s with libpg_query, the parser of PostgreSQL 17. No other
  module sees a syntax tree. A statement without the words `CREATE`, `ALTER` and `DROP` changes no table and
  is not parsed, because a migration can hold megabytes of rows. `extract.rs` has the `DdlOp`s, and reads
  the words of a statement that does not parse.
- `fold.rs` replays the operations over a model of the schema, and collects what each new file adds.
  `positional.rs` finds the SQL that uses these columns by position.
- `layout.rs` places columns in a row and finds a better order.
- `report.rs` puts the better orders into words, and `fix.rs` into changes of the files.
- `render.rs` prints the result, as text or as GitHub workflow commands. The CLI and the wasm module, and
  whatever wraps them, show the same words because the core writes them. They only say how the user spells the
  start and the command for the edits, and the module explains its second start.

## What is checked

The unit is what one migration file adds: a new table as it stands after the file, or the columns that
the file appends to an existing table. Only these columns can still change places for free. Several
statements of one file count together, because they run together.

**Later files count too.** A finding has to hold after its own file, and again after each later file that
adds columns to the table or changes a type. The number and the fix describe the last state. Otherwise a fix
could make the finished table larger. An order that was fine once stays fine, so a new migration never makes an
older one fail.

**A later file that only drops the table or some of its columns ends no finding.** It can be a file that undoes a
migration, under a name that rowdiet does not recognize, and then the check would lose the finding without a word.
If the drop leaves nothing to save, the finding keeps the number and the fix that it had before. The price is small:
in the complete histories of the projects that we measured, 4 percent of the findings are on tables or columns that
are gone. A drop in the same file does count, because the table never holds the rows of the application.

**The number belongs to one edit.** Two findings on one table can share a part of their savings, for example in
the rounding at the end of the row. Both edits together then save less than the sum.

Older files are read for the tables they leave behind, and nothing in them is reported. If the model
gets an old table wrong, the number of a finding on added columns can be off. The fix still holds,
because it holds for every offset at which the added columns can start.

`--after <version>` says where the new files begin. A list of accepted findings would have to be
refreshed, and a comparison with a git branch needs a checkout with that branch in it. One version gives
the same answer on a laptop, in a shallow clone and in a unit test. It can stay where it is, because a
migration that was fine stays fine. There is one exception. A file with an older version that merges late
changes the table that a newer file meets, and the newer one can then fail. A later start settles that.

Files with that very version count as old, because several files can share a version. Files without a
version count as old as well, because nothing says whether they have run. A start that hides new files is an
error:

- a version past the newest migration
- files without any version
- two folders that use the same version, because one start would hide the new files of the shorter
  sequence

## The number: a typical row

Postgres pads a column up to its alignment, and rounds the whole row up to a multiple of 8 bytes. Padding
in front of the last 8-byte column therefore often costs nothing: without it, the rounding would add the
same bytes. So the number has to include the rounding. A comparison of the gaps between columns finds
savings that the page never shows.

The size of a fixed-width column is known. A value of variable length comes in one of three forms:

| form | when | alignment |
|---|---|---|
| short, 1-byte header | up to 126 bytes | none |
| long or compressed, 4-byte header | above that, or compressed in a wide row | 4 or 8, as the type says |
| pointer to the TOAST table, 18 bytes | moved out of a wide row | none |

In the typical row every column has a value. Every value of variable length is in the short form, and ends
at each offset modulo 8 with the same chance. The exception is `char(n)` with n up to 126: Postgres fills it
up with spaces, so it counts as n + 1 bytes. `Offsets` carries the distribution as counts of eight rows, so
all sums are whole numbers.

We loaded 287 tables that have a finding into Postgres 16, in both orders, and compared the rows on their
pages. The tables are the layouts of real projects and random ones. The predicted saving was 6.6 bytes per
row on average. No row that Postgres stored in the same forms got longer.

| rows filled with | saved per row |
|---|---|
| short texts | 6.7 bytes |
| lengths guessed from the column names | 5.1 bytes |
| texts from 0 to 5,000 bytes | 4.5 bytes |
| many NULLs | 4.2 bytes |
| texts above 126 bytes only | 3.8 bytes |

## The fix

A fixed-width column whose size is a multiple of its alignment can go to two places where it costs
exactly its size:

- **In front**, behind the leading columns whose sizes are multiples of 8. 8-byte alignment goes first,
  then 4, then 2.
- **At the end of the row**, with the alignments the other way round: 2, then 4, then 8.

**Condition.** The widest alignment moves first. A narrower one only moves while no column that stays
behind it needs a wider one.

**Where the columns stand** decides which of the two places they can use:

- Columns appended to an existing table only use the end, because their first offset is unknown.
- When a later file has added columns behind them, the end is taken. Then a new table only uses the front,
  and appended columns keep their order.
- A change that rowdiet cannot read may have added any column. Its place counts as a column with 8-byte
  alignment, so only columns with that alignment move to the front of such a table.

### No row gets larger

This holds for every value, form and NULL. Take the moving columns out of the row one by one, widest
alignment first. Each one has a size `s` that is a multiple of its alignment `a`, and at that moment
nothing behind it needs more than `a`.

- *Each one takes `s` bytes or more with it.* Let `end(x)` be where the columns behind it end if they start
  at `x`. A later start never gives an earlier end, and a shift by a multiple of `a` shifts the end by as
  much. The column itself starts at `r`, which is `x` rounded up to `a`. So the row ends at
  `end(r + s) = end(r) + s`, which is `end(x) + s` or more. Without the column it ends at `end(x)`.
- *In front they cost exactly their sizes.* They start at a multiple of 8 and their alignments fall, so
  there is no gap between them. They shift what stays by a multiple of every alignment in it.
- *At the end they cost exactly their sizes, too.* Their alignments rise, so the gaps in front of them and
  the rounding of the row add up to one rounding to 8, and every row has that one.

So the new order costs the least that these columns can cost next to the others. A NULL takes no space in any
order, and the argument then holds for the columns that are left. `layout/tests.rs` checks the claim for
every form with up to three columns, and for random rows with more.

### The exception

A row of about 2 kB and more can get larger. Above that size Postgres compresses values or moves them to the
TOAST table until the row fits. A smaller row can fit earlier, keep a value that the larger row moved out, and
so be longer on its page. In the measurement above this happened to 1 row in 1,000.

### What stays in place

- Columns of variable length keep their order among themselves. Which of two texts should come first
  depends on their lengths, and the migration does not contain them.
- `timetz` (12 bytes, aligned to 8) and `macaddr` (6 bytes, aligned to 4) stay, because they shift the
  alignment of what follows.
- A generated column that an `ALTER TABLE` adds splits the list: the columns in front of it are ordered without
  it and those behind it. Postgres adds the columns one by one, and a generated column can only use what is
  there already. A `CREATE TABLE` takes any order, but it has to contain all that its generated columns use. So if it
  has one, the columns of a later `ALTER TABLE` are a list of their own.

### Which order wins

rowdiet tries every cut through the list of columns, where those before the cut go to the front and those
behind it go to the end. Then it tries to move each column alone. The largest saving wins, then the fewest
columns moved, then the fewest places. If there is still a choice, the first column stays first, and more
columns go in front: when a later migration adds a column, that order keeps more of the saving.

**It is a rule, so it can miss a better order.** We compared it with the best order that makes no row
larger, for all 279,936 ways to line up seven columns of the types `boolean`, `smallint`, `integer`,
`bigint`, `uuid` and `text`. In 94 percent there is no better one that is worth an edit. In 2 percent the
rule misses 3 bytes or more, and never more than 4. Most often a `boolean` would fit into a gap in the
middle of the row. In exchange a reader can check each edit by hand.

**The bar is 3 bytes.** Of 4,460 tables in the migrations of open-source projects, 21 would save more than
1.5 and less than 3 bytes. Any bar in that range gives nearly the same result, so there is no option for it.

### The edit in the file

`--fix` makes exactly the edit that the words describe. It works on the text of the statement, because a syntax
tree has no lines and no comments.

- **What moves.** The lines of a column move, with the comment beside it and the comment lines directly above it.
  When columns share a line or stand behind their comma, only their definitions move. Constraints and the other
  commands of an `ALTER TABLE` keep their order.
- **What stays.** Each comma and each line end stays in its place, and so does the semicolon, because the last column
  can have others than the rest. Blank lines stay too, as long as something is left of the group between them. When
  nothing is left, the one above the group goes along, or for the first group the one below it.
- **The check.** The new statement has to parse, to have the old definitions in the wanted order, and to follow the
  rules for comments below. If it does not, there is no edit. The check takes the rest of the statement as it stands.
  So when a generated column gives a statement two findings, one on each side, it gets one edit at a time.

A finding also has no edit in these cases:

- The columns stand in several statements, in a `DO` block or in a `CREATE SCHEMA`.
- SQL in the files uses the columns [by position](#uses-by-position).
- The file is not UTF-8, or it has the character U+FFFD, which stands for broken ones.
- A statement adds two columns of the same name. With `IF NOT EXISTS` Postgres takes the first one, so their order
  decides the type.
- A comma has a line of its own.
- A comment is in the way.

rowdiet looks at the place of a comment and does not read its words. Each place has its own rule:

- **Beside a column or inside its definition** it is about this column and moves with it.
- **Behind the end of the statement** it can be about all of it, or a mark for a tool. For example, Drizzle cuts a file
  at each `--> statement-breakpoint`. So no comment comes into the statement from there. None goes there either,
  because goose and sql-migrate do not see a semicolon that has a block comment behind it.
- **Right above a column** it can be about the whole group, up to the next comment or blank line. No other column comes
  into this group. Only a column that moves can leave it, for a place below no comment. A constraint behind the last
  column can come below another comment.
- **On another line between the columns** it can be about the column above it, or about all that follow. Such a comment
  has a blank line below it, or more or other space in front than the next column, or it stands right below a comment
  beside a column. Then the statement has no edit, and no edit makes such a place.
- **Right below the last column or constraint** it shows that all comments of the statement can stand below their
  columns. Then there is no edit. Below the semicolon a comment belongs to the next statement, unless it is indented.
  One with a blank line above it stays there.
- **On the lines of columns that share one or stand behind their comma** it can belong to any of them, and so can one
  right above such a line. Then no edit moves these columns.
- **Above the statement, or behind the name of the table,** it is about the whole table and stays there.

The place does not tell everything. Comments that stand below their columns look like comments above the next ones when
a constraint follows the last one. A comment such as `-- see above` can have another column above it after an edit, and
the two marks around a region, such as `-- noqa: disable=all` and `-- noqa: enable=all`, can change places.

After the edits `--fix` checks again and goes on until no edit is left, at most 100 times. A statement can have a second
edit, and a later file that changes the table can ask for another order after the first one. `--fix` writes at the end,
and only if each file that has to change is writable and still has the bytes that were checked. A folder needs
`--after`, because without it nothing says which files have run. `--after none` says that none has.

A failed check names the command for the edits, with the newest version in front of all findings. So the same check
passes after the edits, or it names what needs an edit by hand. In rare cases it finds something in an older file then,
because a table can have another best order when the columns of a later file have moved. For a finding in a file without
a version the command has `none`, because each start leaves out these files. Then it can change such an older file, too.
The version is a proposal, so the sentence says what has to be true for it: no later migration has run, and for `none`
no checked migration at all. A wrong version can change a file that has run, and Flyway stops at its checksum then. Git
still has the old file.

The loop is `fix_sources` in `rowdiet-core`, and it works in memory. The command and the build plugins only compare and
write the files. A build plugin has a second start, `fix_after`, because its `after` is from the day when the project
began to use rowdiet. Later migrations can have run since then. The edits cannot begin before `after`. The report says
why the findings in between are still there, and how to leave them out of the check.

In the JSON output, `byte_start` and `byte_end` of an `edit` count the bytes of the UTF-8 text. JavaScript and Java
count in UTF-16, so there the edit belongs to the bytes of the file. A byte order mark counts too, and `TextDecoder` in
JavaScript drops it by default. The edits of a file can be made in any order, because each one replaces a text by
another of the same length. A program that makes them itself also has to check the files again after the edits,
because a finding without an `edit` can have one then. `fix_sources` does that, and the WebAssembly module offers it as
`fix_after`. Before a program writes, it has to make sure that nobody has changed the files.

The order also decides some names and values. Postgres numbers the constraints that would have the same name, for
example two `CHECK`s without a name that use several columns (`t_check`, then `t_check1`), and defaults that share a
sequence take their numbers in the order of the columns. An edit that moves such columns past each other swaps the names
or the numbers. No edit in our measurements does that up to Postgres 17. Postgres 18 also names each `NOT NULL`, and
there one edit swaps two names.

In the 82 sets of migrations that we measured, `--fix` settles 1,427 of 1,542 findings. SQL in the files uses the
columns of 47 others by position, 25 more span several statements, and in 43 a comment is in the way. In 3 cases the
first edit asked for a second one.

## What fails and what warns

A finding gives exit code 1. A warning names a table statement that the parser could not read, a `DO` block
without a body in dollar quotes, or a type that nobody defined. It leaves the exit code at 0, because a correct
migration has to pass even then. Only new files warn. An unreadable `ALTER TABLE` gives no warning if its
words show that it changes no column, for example `ATTACH PARTITION` or `OWNER TO ${owner}`. Everything else
that limits the model is a note in the JSON output.

`rowdiet:ignore` stands in the statement, above it, or behind its semicolon on the same line, and other
comments have no effect. An ignored statement still shapes the model.

## Uses by position

Some SQL uses the columns of a table by their position. When their order changes, it mixes them up, often without an
error. So the fix ends with the first three places that do it:

- `INSERT INTO t` and `COPY t` without column names, and an `INSERT` without them in a `MERGE`
- `SELECT *`, `x.*`, `RETURNING *` and `TABLE t`, for every table in their statement
- all of these in a function, also for every table with a trigger that runs it. The function can give any name to the
  rows of that table, as in `NEW.*`, `($1).*` or `SELECT * FROM new_rows`
- `RETURNS t` and `t%ROWTYPE`
- `CREATE FOREIGN TABLE t`, because a wrapper such as `file_fdw` reads the columns of its file by position

`positional.rs` finds them by the words of a statement, because rowdiet does not parse most of these statements. It
also reads what stands in quotes: the body of a function or a `DO` block, and the SQL in a string that `EXECUTE` runs.

- A use counts at any time, even if it seems to run before the columns exist. The names of the files do not always
  tell what runs first: Spring Boot runs `schema.sql` and then `data.sql`. A function runs at any later time.
- It counts in any schema, because a migration tool can set the schema.
- A use of a partition, a child or a `LIKE` copy counts for its source as well, because it has the same columns. So
  does a use of a temporary copy, and one under another name that the table has had.
- A use of a partitioned table counts for its partitions. Its row triggers run for them too, and get each row in the
  order of the partition.

The list can name a place that does no harm, because a missing place is worse than one too many. Examples are
`EXISTS (SELECT * FROM t)`, and for a partition an `INSERT` into its partitioned table. rowdiet does not see all
uses. For example, it misses these:

- names behind an alias, as in `FROM t AS x (first, second)`
- a row as a whole, as in `t::text` and `ROW (1, 2)::t`, and columns and variables of that type
- SQL that the code puts together when it runs, as in `format('INSERT INTO %I …', name)` and
  `'INSERT INTO t ' || 'VALUES (…)'`, also if the string goes on in the next line without the `||`
- uses of the partitions, copies and triggers that such SQL makes, as in
  `format('CREATE TABLE t_%s PARTITION OF t …', year)`
- SQL in the rows of an `INSERT`, such as the commands in a table of jobs, and the second command of a rule
- a trigger function that gets another name, and SQL in a function of another language, such as plpython
- column numbers, as in `attnum = 2`, and `ALTER TABLE t OF type`, which fails when the order differs
- files and parts of files that only undo a migration, and a `\copy` of psql
- `TABLE t` as a statement of its own or in a loop, and rare spellings such as `COPY BINARY t`, `public . t` and
  `E'INSERT INTO t\nVALUES (…)'`
- the code of the application, and all other code outside the files

## Folding

- **A table is identified by its schema and its name**, each folded by its own quoting: `A.Things` is
  `a.things`, and `a."Things"` is `a.Things`. Postgres folds the ASCII letters of an unquoted name, and so
  does rowdiet. A name without a schema stands for the table in `public`, as with the default search path.
  `SET search_path` is not followed.
- **Types are identified by the last part of their name**, so `pg_catalog.int4` is `int4`.
- `ADD COLUMN` appends. `SET DATA TYPE` changes a column in place. `RENAME` keeps the schema of the table.
  One `ALTER TABLE` first drops columns, then changes types, then adds columns, whatever its written order.
- `DROP COLUMN` keeps the slot of the column: Postgres stores a NULL for it in every later row, so each of
  these rows has a null bitmap. The footprint of a table counts that. A partition or a `LIKE` copy is a new
  table and starts without such slots.
- `ADD PRIMARY KEY` makes its columns NOT NULL. Identity columns and the serial types are NOT NULL as well.
- A table that is only partly known (`INHERITS`, a statement that could not be read, a source outside the
  files) is marked `incomplete`. It has no footprint and no suggestion of its own. Columns that a new file
  adds to it are checked.
- Copies (`LIKE`), partitions and `CREATE TABLE AS` have the order of their source and are left alone.
- A temporary table is left alone. It hides another table of its name until it is dropped, or until the
  file ends.

### DO blocks

The body of a `DO` block is split and read like a file, and folded as if every statement ran. This is the
case that matters, because a guard around a new type, table or column tests that it is missing. After the block
the table is `incomplete`, because the block may have done nothing.

Two things are not modeled, because none of 12,763 migration files needs them: the branches of an `IF … ELSE`
count together, although only one of them runs, and a string that `EXECUTE` runs is not read.

## Types

`catalog.rs` holds the built-in types with the sizes and alignments of `pg_type.dat`. The rules for the
others come from the PostgreSQL source:

- An enum is 4 bytes, a domain is its base type, and `serial` is its integer type.
- Arrays, ranges and multiranges have a variable length. They align to 8 if their element does, else to 4.
- A composite type has a variable length and aligns to 8.
- `char(n)`, also with n = 1, has a variable length. `"char"` in quotes is the 1-byte type.
- `uuid` has 16 bytes and needs no alignment.

A type that nobody defined counts as a text that aligns to 8. The default of `CREATE TYPE` is 4, but with 8
the fix makes no row larger whatever the type turns out to be. The few extension types in the catalog come
from their published `CREATE TYPE` statements.

## Versions and files

`version.rs` reads the numbers at the start of a file name, behind an optional `V`, `U` or `B`, separated by
`_`, `.`, `-` or `:`. `V1718984460_1__x.sql` comes after `V1718984460__x.sql` and before the next version. A
date can have a `T` in front of its time (`2024.01.31T10.00.00.x.sql`). As in Flyway, `2.0` is `2`. A file
without a number uses the name of its folder (`20240101_init/migration.sql`), if the path on the command line
has it.

Projects change the way they write dates, so a date counts as one number with 17 digits:
`2018-03-17-045712` comes after `20170820180453` and before `20190101`.

The versions of all files form one sequence, because Flyway sorts across its locations. When two folders use
the same plain number, they are separate sequences, and one folder is replayed behind the other. The tables
stay the same, because such folders can also be the parts of one long sequence. Files without a version come
last, in the order in which they are given.

### What undoes a migration

Nothing that undoes a migration is read. Its `DROP TABLE` would hide the table from later files, and what its
`CREATE TABLE` brings back is not new. The words are `down`, `downgrade`, `undo`, `revert`, `reverse` and
`rollback`, also in capitals, and `up`, `do` and `deploy` say the opposite. Four kinds of files undo a migration:

- **A folder has such a word as its name**, also with an `s` at the end, as in `rollback/1_x.sql` and
  `reverts/2024/1_x.sql`. If this is true of all files, they are read. So a service that is called `undo` needs a
  run of its own.
- **A file has the word at one end of its name**, as in `1_x.down.sql`, `1_x_rollback.sql`, `1_x/down.sql` and
  `rollback_1_x.sql`, or it has `rollback` right behind its version, as in `1_rollback_x.sql`. It also needs a
  forward file with the same folder and version, so `2_drop_rollback.sql` is read when it stands alone.
- **A file has `undo`, `revert` or `down` right behind its version.** A migration can be called `1_down_payment.sql`
  or `1_revert_x.sql` as well, and the migrations of one day often share a version. So the names have to agree,
  too: `1_revert_x.sql` and `1_undo_x.sql` undo `1_x.sql` or `1_create_x.sql`, and `1_down_x.sql` undoes
  `1_up_x.sql`. This is how the files of 517 public projects are called.
- **An undo file of Flyway** begins with `U` and stands next to a `V` file with the same version. Alone it is
  read, because refinery uses the `U` for a forward migration.

A file such as `99_rollback.sql` or `57_undo.sql` is read when no other file has its version. Public projects use
both kinds of names in both ways: for a script that takes everything back, and for the tables of an undo feature.

A file can also hold both directions. The half behind a mark is left out, and `split.rs` lists the marks of the
tools that have them, such as `-- +goose Down`. Handwritten marks count, too. A `-- Down Migration` has to
stand behind a statement, because above all of them it is a heading.

Entries that start with a dot are skipped, and links to folders are not followed, so a loop of links cannot
bring in a file twice. Both are read when the command line names them. A link to a file is always read. The JVM
adapters follow the same rules.

## Parser

libpg_query, the parser of PostgreSQL 17, reads the statements. It is C, so each build needs a C compiler and
libclang. It cannot be built for `wasm32-unknown-unknown`, which has no libc and no `setjmp`. The website
therefore runs a `wasm32-wasip1` module, and `wasm/README.md` has the recipe. Until 0.1 the library had
sqlparser as a second parser, which needs neither. In the 82 sets of migrations that we measured it left 43
more statements unread than PostgreSQL's own parser, and it doubled the work on every new kind of statement.

## Platform

64-bit Postgres, where `MAXALIGN` and the widest alignment are 8. A 32-bit variant would be a parameter of
`layout.rs`.
