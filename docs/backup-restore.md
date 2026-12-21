# Backup and restore

CLI v0.0.24 uses `hubuum_client` 0.22.0, which targets Hubuum server v0.0.25.
Backups and restore staging/confirmation require administrator access.

## Prepare the server

**Breaking server target:** upgrade to v0.0.25 before adopting this CLI. Stop
writers, retain a PostgreSQL snapshot and matching pre-upgrade binaries, and
apply migrations during a quiet period with `hubuum-admin --migrate`. Deploy
matching API, worker, administrator, template-worker, and restore-executor
binaries together. Keep task workers enabled for durable computed-field repair.

Backup and restore operations now spool private replayable files. Provide writable
temporary disk at the server's `TMPDIR` (normally `/tmp`) and upgrade restore
executors before staging new restores; old executors cannot read chunked stages.
Complete or expire those stages before rolling back the migration. Administrator
verification and restore enforce `--restore-max-upload-bytes`, including piped
input; increase that explicit limit for larger artifacts. See the
[server v0.0.21 release notes](https://github.com/hubuum/hubuum/releases/tag/v0.0.21).

When upgrading from before v0.0.20, also replace empty or whitespace-only local
principal names with new accounts and reassign group memberships; correct
external names at the identity provider. Older event readers cannot read the
authentication event catalog entry, and binary-only rollback is unsupported.
Follow the [v0.0.20 migration notes](https://github.com/hubuum/hubuum/releases/tag/v0.0.20).
Direct connections require HTTP/1.1; a reverse proxy may accept HTTP/2 with
HTTP/1.1 upstream connections.

When upgrading from before 0.0.18, also follow the collection-sink migration;
from before 0.0.17, follow the notification migration. Optional Treetop
installations require protocol 0.1 and compatible policy bundles. When upgrading
from before 0.0.15, existing enforced objects start pending; request schema
revalidation. Review [schema evolution](schema-evolution.md).

Server v0.0.21 retains the format 10 backup output introduced in v0.0.20, preserving
shared computed-definition history alongside query-usage declarations and
directional relation labels.
Older servers cannot restore format 10. Formats 6–9 remain accepted with the
server's compatibility defaults for fields they do not contain.
Native indexes and their ownership records are not portable backup content;
reconcile restored intent on the destination server. Keep pre-upgrade artifacts
intact for recovery with matching older binaries. Restore format 5 artifacts
with the matching older server, then migrate and take a new backup. Changing
`backup_version` does not convert a backup.

The Project 3 server branch writes format 12. The released CLI and SDK can
stage only formats 6 through 10. Keep the original file and use matching
Project 3 restore tools for newer formats. A successful download alone does
not establish that the installed restore reader supports the file.

## Create a backup

```sh
hubuum-cli backup create --file hubuum-backup.json
hubuum-cli backup create --file state-only.json --include-history false
```

Creation waits up to 300 seconds by default. Use `--timeout` to set the wait
budget and `--poll-interval` to set the interval in seconds. The interval
must be at least one second. For task-based automation, retain the ID returned
by submission.

```sh
hubuum-cli backup submit --idempotency-key nightly-2026-09-09
hubuum-cli backup show 123
hubuum-cli backup download 123 --file hubuum-backup.json
```

Formats 6–10 exclude password hashes, bearer tokens, and token scopes. The manifest
lists excluded data. Privileged integration configuration remains sensitive;
protect the backup accordingly. Saved JSON retains the server's creation instant,
including its UTC offset and fractional seconds, so it can be staged again.

The default HTTP response limit is 16 MiB. To download larger backups, configure
a positive byte count, for example 256 MiB:

```sh
hubuum-cli config set --key server.max_response_body_bytes --value 268435456
```

The same setting is available in TOML or through
`HUBUUM_CLI__SERVER__MAX_RESPONSE_BODY_BYTES`. Restart an existing REPL after
changing it, so its client uses the new limit. Backups are decoded in memory;
allow memory for the response and the parsed document. The CLI pretty-prints
the parsed JSON directly into the temporary file. Its bytes may differ from
the downloaded representation, so a server digest for the original response
does not validate the saved JSON. Full wire-byte verification and streaming
from the network require the published Rust client upgrade.
The server's restore upload-size limit also applies when staging.

## Stage and confirm

```sh
hubuum-cli restore stage --file hubuum-backup.json --receipt restore-receipt.json
hubuum-cli restore status --receipt restore-receipt.json
hubuum-cli restore confirm --receipt restore-receipt.json --yes --wait
```

Staging validates the artifact without replacing data. Its receipt contains the
restore ID, staged SHA-256, and one-time capability. Keep the receipt private and
retain it until recovery finishes. Use the same configured server for every step.
The CLI never displays the capability in normal output or semantic pipelines.

Confirmation with `--yes` destructively replaces all Hubuum data. The server first
returns `confirmed`, meaning the restore is queued. `--wait` polls until
`succeeded`, `failed`, or `expired`; only `succeeded` exits successfully.
Without `--wait`, confirmation returns immediately after acceptance.

Server 0.0.21 retains the requirement for fresh approval from an unscoped human user before
confirmation. `--yes` still confirms destructive intent, but does not replace
password approval. Interactive sessions prompt for the acting human's current
password. In scripts, place `--approval-password-file FILE` before `restore`
and protect the file with owner-only permissions. After an ambiguous response,
inspect the receipt and approval evidence before attempting confirmation again.
See [credential approvals](credential-approvals.md).

## Resume monitoring and recover access

```sh
hubuum-cli restore wait --receipt restore-receipt.json --timeout 600
hubuum-cli restore status --receipt restore-receipt.json --output json
```

Both commands work without logging in and send only the receipt capability to
the status endpoint. They continue to work after the restore invalidates existing
bearer tokens. `status` displays the current state; `wait` exits unsuccessfully
on failure, expiry, or timeout. Polling defaults to one second and rejects zero
intervals. `--timeout 0` checks the current status once. The polling timeout is
checked between requests; an in-flight HTTP request can add to elapsed time.

A timeout or interrupted CLI does not cancel the server restore. Reuse the same
receipt to resume monitoring. If the state remains `confirmed`, check the
matching restore executor and its logs. Inspect the returned `error` field for a
failed restore.

After `succeeded`, run the following on the server against the restored database:

```sh
hubuum-admin --reset-password admin
```

Substitute a restored local administrator's name when needed. Log in with the
reset password and issue fresh tokens, including replacements for service
accounts and any CLI `--token-file`. Old passwords and tokens are absent from
formats 6–9 backups. Recheck integration configuration before resuming automation.

## File handling

Backup and receipt files use owner-only permissions (`0600`) on Unix. Existing
files require `--force`. Directories, symbolic links, and devices are rejected;
provide a regular file path. Writes use a temporary file in the destination
directory followed by atomic installation. Failed remote operations leave an
existing destination intact. If installation fails after the content is written,
the error gives the private temporary file path for recovery.

On other platforms, use a destination directory with suitable access controls.

## History-free restores and older artifacts

Server 0.0.21 retains the 0.0.14 fix that preserves live resource revisions and creates current temporal
snapshots when restoring a backup made with `--include-history false`. Default
history-inclusive backups taken afterward remain restorable, including after
further updates and deletions. Earlier history omitted from the artifact remains
absent; the snapshots start a new timeline at the restore boundary. Prefer
history-inclusive backups when the earlier history is needed for recovery.

Existing history-free format 5 artifacts can be restored directly with the
matching 0.0.14 executor. Upgrading binaries alone does not recreate history
missing from a database previously restored by 0.0.13. Restore a valid artifact
using the fixed executor to establish a consistent state before relying on new
backups. Backup creation now rejects inconsistent snapshots instead of producing
an artifact that fails staging. Do not edit revision or history fields to bypass
validation.

The earlier 0.0.13 error, `Full backup live revisions disagree with
'collection_history'`, is covered by a regression check that now requires
successful staging and a complete second-generation restore on 0.0.21.

## Reproduce the integration check

```sh
cargo build --locked
python3 scripts/test-backup-restore.py
```

Python 3.11+ and Docker or Podman are required. Use `--runtime docker` or
`--runtime podman` to select the runtime. The script creates its own disposable
database, pins the server and PostgreSQL images, applies migrations, and starts
the restore executor. It first checks chat webhook presets, real server previews and pacing updates,
structured search, streaming JSONL, fresh
credential approvals, task discovery, and schema evolution. It exercises backups
with and without history, both
confirmation modes, receipt-only status after token invalidation, and recovery
of a deleted object with its original revision and timestamps after password
reset. It also stages a default backup immediately after a history-free restore,
then takes and fully restores another default backup after further updates and
a deletion. Its containers and network are removed
afterward. It accepts no external server URL.
