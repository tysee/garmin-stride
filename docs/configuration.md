# Configuration, privacy and upgrades

[Documentation](README.md) · [Project home](../README.md)

[config.example.toml](../config.example.toml) documents every setting and resource
bound. Secrets live in the environment or a private dotenv file
([.env.example](../.env.example)); file values override environment values. The
terminal menu also reads `garmin.env` in the database directory.

Storage directories must be mode `0700`; databases, sidecars, keys, dotenv files
and Garmin sessions must be `0600` and owned by the process user. Symlinks, hard
links and looser permissions are rejected. Back up SQLite with its backup API or
with all writers stopped, keeping WAL/SHM files together.

Connect tokens are stored in plaintext inside the private session file because
refresh needs them. `garmin logout` deletes that file but does not revoke the
session at Garmin. Stride does not log credentials or protocol payloads. Anything
your assistant reads is shared with that client and its model provider.

`stride serve` writes JSON log lines to stderr. Their fields are codes, counts, times
and the profile's user name, never health values, request or response bodies,
keys or the text of library errors:

- `Garmin call failed` (`warn`): `operation` (method and path, with IDs and dates shown as
  `{}`), `failure`, `http_status`, `retry_after_s`, `duration_ms` and `attempt`.
- `request refused` (`warn`): `reason` (`no_header`, `duplicate_header`, `bad_scheme`,
  `malformed_key`, `unknown_key` for an unknown, revoked or expired key or a disabled
  user, `bad_host`, `cross_origin`, `query_string`, `network_gate` when another Garmin
  operation holds the slot), `status`, `path_class` (`mcp`, `health`, `docs`, `other`)
  and `remote`, the peer address (the HTTPS proxy's, behind one).
- `MCP tool call`: `tool`, `user`, `result` and `duration_ms`, never the arguments; `info`
  when it succeeded, `warn` otherwise.
- `error` lines name the `operation` and an `error_kind` such as `sqlite_database_busy`.

Garmin requests have timeouts and size limits. Reads retry a bounded number of
times; logins, rate limits and writes with an unknown outcome stop and tell you.
Saved data stays readable after a failed sync, with its last successful sync time.

Configurations written before a section existed keep loading: every section of
`[scheduler]`, `[scheduler.due]` and `[webhook]` is optional and off by default.
A misspelled key in any section is refused rather than ignored.

## Upgrade to a new release

Replacing the `stride` binary does not migrate any storage. Before starting `serve`
on the new binary, run both commands below, as the account that owns the data
(the installer's `stride` launcher already does that):

| Command | Migrates | Run it |
| --- | --- | --- |
| `stride --config SERVER_CONFIG users init` | The access registry: users, keys and grants (`access.registry_path` of the server config) | Once, with the server config |
| `stride --config PROFILE_CONFIG init` | One profile database: activities, health, workouts and events | Once per profile |

With the installer's layout, the server config is `/etc/garmin-stride/config.toml` in
system mode and `<data>/config.toml` in user mode; profile configs are
`<data>/profiles/<name>/config.toml`, and the `stride` launcher already points at the
last installed profile:

```sh
sudo systemctl stop garmin-stride.service      # system mode
stride --config /etc/garmin-stride/config.toml users init
stride init
sudo systemctl start garmin-stride.service
```

Both commands are idempotent and keep existing users, keys and data. Skipping
`users init` leaves the server and every `stride users` command refusing to open the
registry with "access registry schema N is older than this release needs"; skipping
`init` makes profile reads stop with "unsupported database schema".

**0.5.x to 0.6.0:** the registry moves to version 3 (the `background_sync` grant)
and each profile database to schema 16 (activity details, the event journal and the
scheduler). Users registered before 0.6.0 keep `background_sync` off; only
`stride users allow-background-sync USER` turns it on.

**0.7.x to 0.8.0:** each profile database moves to schema 17 (the
`daily_summary_updated` event and the scheduler's record of yesterday's final read);
the registry is unchanged. Event numbers carry on, so a receiver's `after_seq` stays
valid. A 0.7.x binary cannot open a schema-17 database. Days before yesterday that went
stale under 0.7.x stay as they are; refresh them once with
`stride health sync --start ... --end ...`.

**0.8.x to 0.9.0:** no schema change; replace the binary and restart the server. Sleep
records stored before 0.9.0 carry no `confirmation` and count as final. An external
loop or timer that ran `stride scheduler tick` at fixed times can give way to
`[scheduler] extra_ticks`; a config that sets it no longer loads in 0.8.x.

**0.9.x to 0.10.0:** no schema or configuration change; replace the binary and restart
the server. The server's JSON log lines now carry fixed cause fields (`failure`,
`http_status`, `operation`, `error_kind` and others described above) instead of library
error text, so a log filter that matched the earlier messages needs updating.

**0.10.x to 0.11.0:** no schema or configuration change; replace the binary and restart
the server. Pool swims imported earlier show their intervals after one read by ID
(`stride garmin details ID`), and swim workouts that were read-only because of a stroke
become editable after `stride workout sync`. A 0.10.x binary cannot read swim details or
workouts with a stroke that 0.11.0 stored; sync those again after a downgrade.

**0.10.1 to 0.10.2:** no schema, configuration or runtime change. Releases are now
published by merging a pull request from `main` into `release`; the release workflow
creates the `v<version>` tag (see [deployment](deployment.md#raspberry-pi)).

**0.10.0 to 0.10.1:** no schema, configuration or runtime change. Release assets now
carry only the Linux x86_64 archive and image; package aarch64 locally with
`deploy/package.sh aarch64` (see [deployment](deployment.md#raspberry-pi)).

<details>
<summary>Upgrading an older development install</summary>

`GARMIN_PACE_HTTP_TOKEN` (the shared token of the earlier garmin-pace releases)
is gone. Add `[access]` plus the HTTP `max_connections` and
`connection_lifetime_seconds` settings from the current example, run
`stride users init`, issue per-user keys, fix ownership and modes, then run
`stride init`. These commands apply the current registry and profile migrations.
Profile schema 10 includes Coach storage and the standalone library index. Use
the `http` timeouts from the current example if the assistant should save to Garmin.

For an old Podman volume, stop everything and move the database, its WAL/SHM files
and `garmin-auth` together into `/data/private/` with private modes. Image builds
do not migrate volumes, and an empty database at the new path does not contain your
history.

</details>

## Garmin API access

- **Personal API key** reads activities and the seven Personal API health datasets.
- **Connect session** reads training readiness, strength sets, workouts, Coach and
  devices, and writes workouts and benchmarks. `stride garmin login` signs in with
  your email, password and MFA code,
  then stores refreshable tokens. Your password is not stored. This uses unofficial
  Connect endpoints, which Garmin may change or block.

### Network path, proxies and trust roots

Garmin requests honor `HTTPS_PROXY`, `ALL_PROXY` and `NO_PROXY` from the environment
of the process that runs Stride, and on Linux the trust store named by `SSL_CERT_FILE`
or `SSL_CERT_DIR`. A new terminal, service or agent tool starts with its own
environment, so these values do not carry over by themselves. To pin them for every
launch of a profile, set them in `[garmin]`:

```toml
proxy_url = "http://proxy.internal:3128"   # replaces the environment's proxy
extra_ca_file = "egress-ca.pem"            # PEM roots added to the platform store
```

`proxy_url` takes no credentials, path or query; a proxy that needs credentials stays
in the environment. TLS verification is never disabled. Relative paths resolve beside
the config file.

To change them without an editor, open **Configuration → Garmin network** in the menu
or run `stride config network` (no flags shows the current values; `--proxy-url URL`,
`--clear-proxy`, `--extra-ca-file PATH`, `--clear-ca`). Only those two lines of
`[garmin]` change; comments and every other setting stay byte-identical. The candidate
is validated (proxy form, readable PEM roots) before it atomically replaces the file,
so a rejected value leaves the file untouched. The editor refuses a symbolic link and
needs write access to the config directory; a running MCP server applies the change
after a restart. The menu screen also runs `stride doctor` on request.

These keys cover every Garmin request, including the MCP server's. Incoming MCP
traffic has no proxy setting here: public access goes through the managed HTTPS
proxy, shown under **Configuration → Internet access (HTTPS)** (see
[deployment](deployment.md)).

`stride doctor` sends one keyless HTTPS request to each Garmin host (Personal API,
Connect, SSO, token) through the same client, and prints each host's route (direct or
which proxy, after NO_PROXY exemptions) and the trust settings in effect. Any HTTP status, including 401 or 404, proves the path but says nothing
about keys; a failure names its cause: DNS, proxy unreachable, proxy refused the
tunnel, untrusted certificate, timeout or connection refused. Run it from the same
terminal, service or agent tool that will run Stride, before entering a key. Sync and
login errors carry the same cause, host and route, never URLs, headers or keys.

Health sync needs both credentials because it imports all eight datasets. The
official [Training API](https://developer.garmin.com/gc-developer-program/enterprise/training-api/)
is not implemented; a Personal API key cannot write workouts.

## Background sync and webhook settings

`[scheduler]` and `[webhook]` configure the HTTP server's background sync and its
event webhook; both are off by default. [Background sync, events and
webhooks](background-and-webhooks.md) explains what they do and how to turn them on.

| Setting | Default | Meaning |
| --- | --- | --- |
| `scheduler.enabled` | `false` | Run background ticks in `serve --transport http`; each profile also needs `stride users allow-background-sync USER` |
| `scheduler.timezone` | `Asia/Riyadh` | IANA zone for every local time below; daylight saving is followed. Also the zone in which `daily_summary_updated` decides which day is yesterday |
| `scheduler.windows` | 05:30–10:30 every 15 min | Up to 8 morning windows polled often until the day's sleep is synced; yesterday's final read waits for the sleep, with one fallback read at their end |
| `scheduler.extra_ticks` | none | Up to 24 local times (`"HH:MM"`) of extra ticks every day, at night and in backoff too; one missed while the server was down runs when it is back |
| `scheduler.day_interval_minutes` | `60` | Interval outside windows and after waking; also how often today's daily summary is refreshed |
| `scheduler.night_from`, `night_to`, `night_interval_minutes` | 23:00, 05:00, `0` | Night spacing; `0` sleeps until the night ends |
| `scheduler.min_interval_minutes`, `jitter_percent` | `5`, `10` | Floor and random spread of every interval |
| `scheduler.coach_interval_minutes` | `120` | How often the current Coach week is re-read |
| `scheduler.due.sun` … `sat` | Sun–Thu 21:00, Fri–Sat 13:00 | Daily check time for `workout_due_no_activity` |
| `webhook.enabled`, `webhook.url` | off, none | Signed POST of each event; `https`, or `http` only to a literal loopback address |
| `webhook.timeout_seconds` | `10` | Connect and total timeout per request (1–60) |
| `webhook.max_attempts`, `backoff_base_seconds` | `8`, `30` | Retries double from the base up to one hour, ±20% |
| `webhook.max_age_hours` | `24` | Older events are closed as expired instead of sent |
| `webhook.proxy_url`, `extra_ca_file` | none | Receiver proxy and PEM roots, as for `[garmin]` |
| `webhook.signature_style` | `stride` | How requests are signed: `stride`, `standard-webhooks`, `stripe`, `github` or `bearer` ([formats](background-and-webhooks.md#signature-styles)) |
| `webhook.signature_header` | `Stripe-Signature` | Header name for the `stripe` style only; must not be a header Stride sets itself |

The webhook signing secret is not a configuration value. It is
`STRIDE_WEBHOOK_SECRET` (at least 16 characters) in each profile's private
`garmin.env` beside its database, next to the Personal API key, and is read only
from there, never from the server's environment. Every signature style uses this one
secret. For `standard-webhooks`, store it as `whsec_<base64>` (the form such receivers
generate): Stride then signs with the decoded bytes. A `whsec_` value that is not valid
Base64 stops delivery with a configuration error, and nothing is sent.
