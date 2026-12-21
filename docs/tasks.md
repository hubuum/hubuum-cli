# Task discovery

Server v0.0.16 retains task targets, submitted options, and output availability.
The CLI exposes this data in `task show` and uses typed discovery filters in
`task list`. Absent metadata on older tasks stays absent; false option values are
preserved.

```sh
hubuum-cli task list --kind export,backup --status succeeded,failed --where terminal equals true --all
hubuum-cli task list --kind backup --where backup_include_history equals false
hubuum-cli task list --kind schema_validation --where class_id equals 42 --where schema_revision equals 3
hubuum-cli task list --where created_after equals 2026-09-01T00:00:00Z --where output_state equals available
hubuum-cli task show 123 --output json
```

Kinds are `export`, `import`, `backup`, `reindex`, `remote_call`, and
`schema_validation`. Statuses include `queued`, `validating`, `running`, `succeeded`,
`partially_succeeded`, `failed`, and `cancelled`. Kind and status accept
comma-separated sets; existing CLI aliases continue to work.

Each `--where` uses `FIELD equals VALUE`, and fields cannot be repeated.
Timestamp bounds use the named `_after` and `_before` fields and RFC3339 values.
Boolean values are `true` or `false`; IDs and revisions must be positive.
The client validates combinations of task kinds and specialized filters before
sending. Pagination preserves all typed filters. REPL Tab completion offers the
supported filter fields and values where available.

| Area | Discovery fields |
| --- | --- |
| Lifecycle | `terminal`, `cancel_requested`, `terminal_reason`, `output_state` |
| Attribution | `trace_id`, `submitted_by` |
| Time | `created_after`, `created_before`, `started_after`, `started_before`, `finished_after`, `finished_before` |
| Targets | `class_id`, `object_id`, `collection_id`, `class_relation`, `object_relation` |
| Schema/rebuild | `schema_revision`, `computation_revision`, `schema_work_kind`, `schema_work_status` |
| Remote | `remote_target_id`, `remote_side_effect_state` |
| Export | `export_scope_kind`, `export_template_id`, `export_has_warnings`, `export_truncated` |
| Import | `import_dry_run`, `import_atomicity`, `import_collision_policy`, `import_permission_policy`, `import_has_failed_items` |
| Backup | `backup_include_history` |

`task show` includes retained details, including target identity and submitted
options, for supported task kinds. Output availability distinguishes retention
state from task success; an older successful task may no longer have downloadable
output. Discovery does not add generic output-download commands: use the existing
export, import, backup, and schema commands for their respective artifacts.

## Wait for an existing task

Use the same task ID after leaving the REPL, restarting the CLI or losing a
connection. Both the shell and the REPL use the same command.

```sh
hubuum-cli task wait 123 --timeout 300 --poll-interval 2
hubuum-cli task wait --id 123 --timeout 0 --output json
hubuum-cli task show 123
```

The default local timeout is 300 seconds. The default poll interval is one
second and must be positive. A zero timeout checks once. A request in flight
can finish after the local deadline. A timeout, disconnect or Ctrl-C stops
local observation. Only an explicit `task cancel` requests cancellation.

On success, including partial success, `task wait` prints the task record.
Inspect the JSON status and failure counts before consuming results.
Cancellation, failure, timeout and connection errors exit nonzero. Use
`task show` to inspect the last known status and `task wait` to resume.
Waiting does not fetch the output. Check availability and output expiry
separately from the execution deadline. A zero or inconsistent total displays
as unknown in text. JSON preserves the server's counts.

## Wait while submitting

With `--wait`, `export run`, `import submit` and `remote-target invoke` check
the polling interval before submitting. Use at least one second. A zero
`--timeout` still allows one status check.

A successful or partially successful export or import uses the final task
record to request the output directly. Failed or cancelled tasks report
their status and exit nonzero without downloading output. You can still
inspect an import separately with `import results`.

## Protected retries

After a lost response, check for the original task. For commands that support
a key, keep the same key and payload for a safe retry. A changed request can
conflict with an existing key. A reserved key or recognized expired receipt
creates no new work. A new key can start a second operation. If the server
recognizes a legacy submission but cannot verify it, inspect the original task
before deciding whether to start new work.

Temporary capacity limits can clear as tasks finish or retained content is
cleaned up. An exhausted cumulative work budget needs a smaller request or a
policy change. For identity or reconciliation failures, wait for recovery.
An unfamiliar reason falls back to the ordinary HTTP error.

These commands use the released Rust client 0.22.0 and server v0.0.25.
The released SDK treats `waiting` as an unknown nonterminal status and
continues polling. Extended discovery, UUID lookup, named waiting states and
response metadata require a later client release. The CLI does not make separate
HTTP requests for them.
