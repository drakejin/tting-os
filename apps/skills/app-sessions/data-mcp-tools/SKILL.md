---
name: data-mcp-tools
description: Descriptions of the data transfer tools on the app server's data MCP (`/mcp/data`): get_data_schema · export_rows · import_rows. For backup, restore, moving to another computer and moving data in from another system.
---
# Data transfer tools

The app server's data MCP (`http://127.0.0.1:7990/mcp/data`). Chat and Run sessions do not get these tools. Both servers keep running while you transfer.

Rows travel in each table's SQLite storage shape: column names as they are, times as UTC milliseconds (integers), JSON as text, true/false as 1/0. App tables (`db: app`) are written by the app server, memory tables (`db: memory`) by the memory server. Row numbers (`INTEGER PRIMARY KEY` such as `items.seq` or `truth_judgments.id`) belong to one data folder: they are exported for paging, but import ignores them, matches rows by `natural_key` and gives new rows new numbers.

To move data in from another system, read `get_data_schema` first, convert the rows to that shape, and put them with `import_rows` table by table in `import_order`, each table in primary key order. Keep the `last_key` of each batch so you can continue from there if interrupted.

## get_data_schema
Returns the format (`format`, `format_version`), the last applied migration of each database (`schema`), `instance` (the fixed id of this data folder, to tell apart two folders served at the same address) and every transferable table: `primary_key`, `natural_key` (the columns import matches rows by; it differs from the primary key only for row number tables), `import_order` (parents first), current `rows`, `change_column` (the time column `since` filters on, or null), `columns` (JSON Schema: types, required columns, allowed values, defaults) and `refs` (foreign keys). `excluded` lists the tables that are never transferred and why (derived indexes, caches, marketplace, secrets, per-folder state).

## get_data_schema.args.db
`app` or `memory`. Leave empty for both.

## get_data_schema.args.table
One table name. Leave empty for all tables.

## export_rows
Reads one page of a table in primary key order, row numbers included. Pass the returned `next_cursor` as `after` for the next page; it is null at the end. A page holds up to `limit` rows or about 1 MB. To pick up rows that changed while you were copying, export again with `since`.

## export_rows.args.db
`app` or `memory`.

## export_rows.args.table
Table name from `get_data_schema`.

## export_rows.args.after
`next_cursor` of the previous page. Leave empty to start from the first row.

## export_rows.args.limit
Rows per page (default 200, max 500).

## export_rows.args.since
UTC milliseconds. Only rows whose `change_column` is at or after this time. A table whose `change_column` is null returns all rows.

## import_rows
Writes up to 500 rows of one table in one transaction; foreign keys are checked at the end, so the order of rows within a call does not matter. If any row is wrong nothing is written, and `errors` gives each row's `index`, `column`, `code` (`unknown_table` · `unknown_column` · `missing_field` · `invalid_value` · `check_failed` · `unique_conflict` with the `key` of the row already holding the value · `missing_parent` · `too_large`) and `message`; an error about the whole call has `index` null. Rows match by `natural_key` (NULL equals NULL): `insert` skips rows that already exist (`skipped`), `upsert` overwrites the given columns (`updated`), so sending the same batch again gives the same result. Answers `inserted`, `updated`, `skipped` (keys), `adjusted`, `errors` and `last_key`; keys are `{column: value}` objects of the `natural_key`. It writes the search index records and screen updates that the app's own writes make, and starts nothing: no Run, output, watch check or trigger.

## import_rows.args.db
`app` or `memory`.

## import_rows.args.table
Table name. Import tables in `import_order`.

## import_rows.args.rows
Rows in the storage shape `get_data_schema` describes (at most 500). Values the app would act on again are changed and listed in `adjusted`: runs in `queued` · `planning` · `working` · `waiting` become `stopped`, outputs in `queued` · `sending` become `held`. `app.truth_judgments` and `memory.activities` are append-only: existing rows are never changed, even with `upsert`. New `memory.activities` rows get negative numbers in import order, outside the auto-trigger feed, and Slack handoff activities are recorded as already handed off. `app.files` rows do not carry the file contents (`data/files/<id>/<name>`).

## import_rows.args.mode
`insert` keeps existing rows; `upsert` overwrites the given columns of existing rows.

## import_rows.args.dry_run
If true, checks everything and rolls back. The answer shows what would happen.
