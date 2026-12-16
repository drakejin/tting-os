---
name: data-mcp-tools
description: Descriptions of the data transfer tools on the app server's data MCP (`/mcp/data`): get_data_schema · export_rows · import_rows. For backup, restore, moving to another computer and moving data in from another system.
---
# Data transfer tools

The app server's data MCP (`http://127.0.0.1:7990/mcp/data`). Chat and Run sessions do not get these tools. Both servers keep running while you transfer.

Rows travel in each table's SQLite storage shape: column names as they are, times as UTC milliseconds (integers), JSON as text, true/false as 1/0. A row exported and imported again is the same row. App tables (`db: app`) are written by the app server, memory tables (`db: memory`) by the memory server.

To move data in from another system, read `get_data_schema` first, convert the rows to that shape, and put them with `import_rows` table by table in `import_order`. Keep the `last_key` of each batch so you can continue from there if interrupted.

## get_data_schema
Returns the format (`format`, `format_version`), the last applied migration of each database (`schema`) and every transferable table: `primary_key`, `import_order` (parents first), current `rows`, `change_column` (the time column `since` filters on, or null), `columns` (JSON Schema: types, required columns, allowed values, defaults) and `refs` (foreign keys). `excluded` lists the tables that are never transferred and why (derived indexes, caches, marketplace, secrets).

## get_data_schema.args.db
`app` or `memory`. Leave empty for both.

## get_data_schema.args.table
One table name. Leave empty for all tables.

## export_rows
Reads one page of a table in primary key order. Pass the returned `next_cursor` as `after` for the next page; it is null at the end. A page holds up to `limit` rows or about 1 MB. To pick up rows that changed while you were copying, export again with `since`.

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
Writes up to 500 rows of one table in one transaction. If any row is wrong nothing is written, and `errors` gives each row's `index`, `column` and reason. Rows match by primary key: `insert` skips keys that already exist (`skipped`), `upsert` overwrites the given columns (`updated`), so sending the same batch again gives the same result. Answers `inserted`, `updated`, `skipped` (keys), `errors` and `last_key`. It writes the search index records and screen updates that the app's own writes make, and starts nothing: no Run, output, watch check or trigger.

## import_rows.args.db
`app` or `memory`.

## import_rows.args.table
Table name. Import tables in `import_order`; within one call the order of rows does not matter.

## import_rows.args.rows
Rows in the storage shape `get_data_schema` describes (at most 500). Refused because the app would run or send them again: runs in `queued` · `planning` · `working` (import as `stopped`) and outputs in `queued` · `sending` (import as `held`). `app.truth_judgments` and `memory.activities` are append-only: existing rows are never changed. A row number key (`INTEGER PRIMARY KEY`, such as `truth_judgments.id`) names a row only inside one database: when the receiving side already has rows of its own, leave it out. The row then gets a new number, and a row whose given values all match an existing row is skipped. `memory.activities` rows without `seq` get numbers at or below 0, outside the auto-trigger feed. `app.files` rows do not carry the file contents (`data/files/<id>/<name>`).

## import_rows.args.mode
`insert` keeps existing rows; `upsert` overwrites the given columns of existing rows.

## import_rows.args.dry_run
If true, checks everything and rolls back. The answer shows what would happen.
