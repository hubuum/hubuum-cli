# Client and server compatibility

Hubuum CLI, `hubuum_client`, and the Hubuum server are versioned independently.
Each CLI release pins a `hubuum_client` version; that client library declares
and reproducibly tests its Hubuum server target. CLI v0.0.24 uses
`hubuum_client` 0.22.0, which targets Hubuum server v0.0.25.
The CLI inherits this compatibility target from its client dependency and runs
its own integration checks against the same pinned server. Command availability
against other server versions is not guaranteed.

<!-- markdownlint-disable-next-line MD033 -->
<span id="authentication-project-candidate"></span>

## Authentication upgrade

CLI v0.0.24 uses published `hubuum_client` 0.22.0 and targets server
v0.0.25, pinned by image digest in `Cargo.toml`. A local release build passed
the pinned backup/restore suite and all 54 checks for LDAPS, Keycloak ID token,
Keycloak UserInfo and synthetic OAuth against the released server.
See [verification evidence](docs/compatibility-evidence.md#cli-v0024).
Earlier project-candidate qualification records remain historical evidence.
Server v0.0.25 requires an offline migration and coordinated upgrade; follow its
[upgrade and recovery instructions](https://hubuum.github.io/hubuum/v0.0.25/security_candidates/#upgrade-and-recovery).

**Breaking script behavior:** password prompting requires a terminal. Supply a
protected configured password or `--token-file` for unattended use. For browser
login, select an advertised immutable `--auth-provider` and use `--no-browser`
for explicit remote completion. The legacy local/LDAP scope and PAT interfaces,
backup formats and existing session cache format remain supported.
The new provider sessions have separate file and keychain entries. After using
a preview build, sign in again with `--auth-provider`.
`HUBUUM_CLI_PROFILE_DIR` provides a new optional absolute filesystem profile root;
it does not migrate or modify the default profile.

## Compatibility matrix

| CLI version | `hubuum_client` dependency | Client's Hubuum server target | Status |
| --- | --- | --- | --- |
| 0.0.24 | 0.22.0 | 0.0.25 | Browser and remote login, provider administration, fresh approvals and manual membership by ID |
| 0.0.23 | 0.21.0 | 0.0.22 | Published SDK and immutable server verified on 2026-11-09; runtime discovery, revision conflicts, delegated integrations, and complete restore workflows passed |
| 0.0.22 | 0.20.0 | 0.0.21 | Published SDK and immutable server verified on 2026-10-26; complete discovery, suggestion, and restore workflows passed |
| 0.0.21 | 0.19.0 | 0.0.20 | Flexible history times, timeline comparisons, and clearer detail rendering |
| 0.0.20 | 0.19.0 | 0.0.20 | Related-object list filters, richer pipelines, structured output, and validated SDK IDs |
| 0.0.19 | 0.17.0 | 0.0.20 | Persistent sessions, historical views, credential activity, hydration, and query observation controls |
| 0.0.18 | 0.16.0 | 0.0.20 | Rotating interactive sessions and backup format 10 |
| 0.0.17 | 0.15.1 | 0.0.19 | Previous release; structured JSON command diagnostics |
| 0.0.16 | 0.15.1 | 0.0.19 | Previous CLI release; command tracing and adaptive grouped table headers |
| 0.0.15 | 0.15.0 | 0.0.19 | Previous CLI release; query usage, system notifications, structured streaming, backup output 9 and restore input 6/7/8/9 |
| 0.0.14 | 0.14.1 | 0.0.18 | Previous CLI release; collection-owned integrations, direct sink grants, backup output 8 and restore input 6/7/8 |
| 0.0.13 | 0.13.0 | 0.0.17 | Previous CLI release; chat webhook presets, notification policies, backup output 7 and restore input 6/7 |
| 0.0.12 | 0.12.0 | 0.0.16 | Previous CLI release; structured search, credential approvals, task discovery, and backup format 6 |
| 0.0.11 | 0.10.1 | 0.0.14 | Previous CLI release; backup format 5, queued restores, and restorable follow-up backups |
| 0.0.10 | 0.9.1 | 0.0.9 | Previous CLI release |
| 0.0.9 | 0.9.0 | 0.0.9 | Previous CLI release |
| 0.0.8 | 0.8.0 | 0.0.8 | Previous CLI release |
| 0.0.5 | 0.7.2 | 0.0.5 | Previous CLI release |
| 0.0.4 | 0.7.1 | 0.0.4 | Previous CLI release |
| 0.0.3 | 0.6.1 | 0.0.3 | Previous CLI release |
| 0.0.2 | 0.5.1 | 0.0.2 | Previous CLI release |
| 0.0.1 | 0.4.0 | `main@eed194f2339ce221ef251a14062e2a37850186b1` | Historical pre-release snapshot; no stable server target was declared |

## Before upgrading

CLI v0.0.23 requires Server v0.0.22 for runtime settings, including the
query-observation aliases. Upgrade all server replicas and workers together
after applying its migrations. Use `admin settings describe --group` to inspect
server-provided field and enum help. Partial edits and resets require a fetched
revision; stale revisions need review before retrying. The removed legacy API
is no longer used as a fallback. Review the server release notes for template
fuel and rendering changes.

CLI v0.0.22 requires Server v0.0.21 for discovery and suggestions. Apply the
server migrations and upgrade its API, worker, template-worker, and restore
executor together before updating the CLI. Provide writable temporary disk
for backup and restore spooling; keep a pre-upgrade snapshot for rollback.

Scripts must accept field depths of 0–32 and use `Source` plus structured `Path`
for field identity. Display previews are bounded, and a passing schema sample
does not prove whole-class compatibility. Stage, analyze impact, and activate
explicitly. Machine-format diagnostics now use stderr; update scripts that
previously captured warnings or errors from stdout. Debug JSON keeps diagnostics
embedded. See [release evidence](docs/compatibility-evidence.md#cli-v0022-discovery-and-schema-suggestions).

The output-theme changes require no CLI configuration or existing theme-file
migration. **Breaking Rust theme API:** use `resolve_theme` or `catalog` instead
of constructing `Theme` with a struct literal, update exhaustive `ThemeRole`
matches, and use `RoleStyle::new(...).with_dimmed(...)` or add the `dimmed` field
to style literals. `role_style` returns effective inherited styles.

CLI v0.0.21 adds flexible history times and timeline comparisons using the same
client 0.19.0 and pinned server v0.0.20. Upgrading from v0.0.20 requires no
server, backup, session, or script migration. Full RFC3339 history timestamps
keep their as-of meaning; shortened dates select changes within a UTC interval.
See [history usage](docs/history.md) and the
[pinned verification](docs/compatibility-evidence.md#cli-v0021-history-selectors-and-comparisons).

CLI v0.0.20 upgrades to client 0.19.0 and adds
[related-object list filters](docs/object-workflows.md#filter-lists-by-related-objects).
**Breaking validation:** zero and negative resource IDs are rejected locally;
replace sentinel IDs in scripts or fixtures with positive resource IDs. The
server target, backup formats, and session caches are unchanged. See the
[upgrade verification](docs/compatibility-evidence.md#cli-v0020-client-v0190-and-related-object-lists).

**Breaking pipeline and validation changes in v0.0.20:** review the
[release migration notes](CHANGELOG.md#v0-0-20) for changed integer sums,
array projection and grouping behavior, reserved DSL words, structured response
selectors, and rejected combinations of command options. The notes include
replacement syntax for scripts and adjustments for Rust library callers.

CLI v0.0.19 targets server v0.0.20 through client 0.17.0. Upgrading from CLI
v0.0.18 requires no server upgrade. When upgrading older installations, upgrade
server API, workers, and restore executors together before using versioned login.
CLI v0.0.19 restores password-session persistence through the SDK's storage API.
Released v0.0.18 kept sessions only in memory; v0.0.19 stores rotating credentials
and coordinates their refresh across CLI processes. Explicit PAT files remain
available for unattended automation. The server target and API routes are unchanged.
The CLI declares no MSRV; its filesystem locking uses Rust 1.89's standard API,
while the SDK retains its declared Rust 1.88 MSRV. The extracted `hubuum-session`
workspace crate declares Rust 1.89. Existing cache formats and keychain account
identifiers are preserved, so this extraction requires no migration.
Session storage defaults to files. `none` uses the SDK's existing in-memory session
API without accessing persistent credential stores. Opt-in `keychain` storage is
available on macOS and Linux; Linux requires a Secret Service on the user's D-Bus session.
This adds `keyring-core` 1.0.1, macOS `apple-native-keyring-store` 1.0.2, and Linux
`dbus-secret-service-keyring-store` 1.0.1 with Rust cryptography and vendored D-Bus.
Linux builds compile bundled libdbus with a C toolchain; no system libdbus or
OpenSSL development package is required. Other platforms retain file
storage and reject explicit keychain selection. See the
[keychain configuration](docs/authentication.md#optional-keychain-storage).
See [authentication](docs/authentication.md) and
[credential approvals](docs/credential-approvals.md).

**Breaking for wrapper-only upgrades:** upgrade `hubuum-room` together with
CLI v0.0.19. The wrapper requires `relation object graph --data`; older CLIs
do not support the flag.

Upgrading to server v0.0.20 requires an offline migration. It emits backup format 10. Keep a
pre-upgrade PostgreSQL snapshot and matching binaries for rollback. Restore
accepts formats 6–10; older servers cannot restore the new output. Follow the
[server release notes](https://github.com/hubuum/hubuum/releases/tag/v0.0.20)
and [backup compatibility](https://hubuum.github.io/hubuum/v0.0.20/backup-restore/).

**Breaking for extension authors in v0.0.16:** rename options named `debug` or
aliased as `--debug`; the host now reserves this flag for command diagnostics.

## Verification evidence

[Detailed evidence and historical migrations](docs/compatibility-evidence.md) retain tested
image identities, dates, suite results, and earlier compatibility limits.

## CLI v0.0.20: client v0.19.0

See [CLI v0.0.20 evidence](docs/compatibility-evidence.md#cli-v0020-client-v0190-and-related-object-lists)
for related-object filtering, SDK validation, and pinned live integration checks.
The server target remains v0.0.20; backup and saved-session formats are unchanged.

## CLI v0.0.19: client v0.17.0

See [CLI v0.0.19 evidence](docs/compatibility-evidence.md#cli-v0019-client-v0170)
for persistent sessions, historical views, the room graph wrapper, and pinned
live integration checks. Backup output remains format 10, with restore input
formats 6–10. No cache migration is required; sign in once to save a session
if you previously used v0.0.18's memory-only login.

## CLI v0.0.18: client v0.16.0

See [CLI v0.0.18 evidence](docs/compatibility-evidence.md#cli-v0018-client-v0160)
for the published SDK checksum, immutable server image, session behavior, and
completed workspace and live recovery checks.

## CLI v0.0.17: client v0.15.1

JSON debug consumers must now read command results from `.data` and diagnostics
from `.debug`. The client dependency and server target remain unchanged. See
[CLI v0.0.17 evidence](docs/compatibility-evidence.md#cli-v0017-client-v0151).

## CLI v0.0.16: client v0.15.1

See [CLI v0.0.16 evidence](docs/compatibility-evidence.md#cli-v0016-client-v0151)
for the tracing contract, pinned server identity, and completed checks.

## CLI v0.0.15: client v0.15.0

See [CLI v0.0.15 evidence](docs/compatibility-evidence.md#cli-v0015-client-v0150)
for the pinned server identity and completed checks.

## CLI v0.0.14: client v0.14.1

See [cli v0.0.14: client v0.14.1](docs/compatibility-evidence.md#cli-v0014-client-v0141) in the historical evidence.

## CLI v0.0.13: client v0.13.0

See [cli v0.0.13: client v0.13.0](docs/compatibility-evidence.md#cli-v0013-client-v0130) in the historical evidence.

## CLI v0.0.12: client v0.12.0

See [cli v0.0.12: client v0.12.0](docs/compatibility-evidence.md#cli-v0012-client-v0120) in the historical evidence.

## CLI v0.0.11: client v0.10.1

See [cli v0.0.11: client v0.10.1](docs/compatibility-evidence.md#cli-v0011-client-v0101) in the historical evidence.
