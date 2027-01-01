# Other tools for column order

These tools also look at the column order of Postgres tables. We checked them at their sources on 30 December
2026. Corrections are welcome.

| tool | what it does | works on | what it needs |
|---|---|---|---|
| **rowdiet** | names the columns to move and the bytes that this saves, and moves them with `--fix` | new tables, and columns added to existing ones | the migration files |
| [Atlas][atlas], check `PG110` | reports a table with "non-optimal data alignment" | new tables | [Atlas Pro and a dev database][atlas-lint] |
| [MigrationPilot][pilot], rule `MP061` | reports a fixed-width column behind one of variable length | new tables | the migration files |
| [ptah][ptah], rule `design/column-alignment` | reports a narrow column in front of a wide one | new tables | the migration files |
| [psql_tetris][ecto] | reorders the columns of an Ecto migration in `mix format` | new tables, and columns added to existing ones | Elixir |
| [pg-schema-diff][psd] | reorders the columns while it plans a migration, unless `--data-pack-new-tables=false` | new tables | a Postgres server |
| [pg_column_byte_packer][packer] | reorders the columns of `create_table` in ActiveRecord migrations, or the tables of a `structure.sql` | new tables, dumps | Ruby and a database connection |
| [pg_column_tetris][tetris] | warns about a `CREATE TABLE`, or rolls it back in strict mode, and audits a database | new tables, existing tables | an extension in the database |
| [postgres_dba][dba], report `x1` (experimental) | estimates what a better order would save | existing tables | a live database |
| [pg-column-tetris][vscode] | reports and reorders a `CREATE TABLE` in the `.sql` files of a project | new tables | VS Code |
| [pgtableoptimizer.com][pto] | reorders a table that you paste | one table | a browser |

[squawk][squawk], a linter for Postgres migrations, has an [open request][squawk-860] for a rule about column
order.

## Which one to use

rowdiet is for the moment before a migration runs, because after that a new order is a rewrite of the table.
It reads the whole series of migrations. So it knows the types that they define and the columns that later
files add, and it checks only what is new.

To look for waste in tables that exist, use `postgres_dba` or `pg_column_tetris` on the database. A better
order for such a table means a copy into a new one, so the saving has to be worth that.

[atlas]: https://atlasgo.io/lint/analyzers
[atlas-lint]: https://atlasgo.io/versioned/lint
[pilot]: https://github.com/mickelsamuel/migrationpilot
[ptah]: https://github.com/stokaro/ptah/blob/master/docs/site/src/content/docs/reference/lint-rules.md
[ecto]: https://hex.pm/packages/psql_tetris
[psd]: https://github.com/stripe/pg-schema-diff
[packer]: https://github.com/braintree/pg_column_byte_packer
[tetris]: https://github.com/rogerwelin/pg_column_tetris
[dba]: https://github.com/NikolayS/postgres_dba
[vscode]: https://github.com/fazejet/pg-column-tetris
[pto]: https://www.pgtableoptimizer.com
[squawk]: https://github.com/sbdchd/squawk
[squawk-860]: https://github.com/sbdchd/squawk/issues/860
