# Background sync, events and webhooks

[Documentation](README.md) · [Project home](../README.md)

By default Stride contacts Garmin only when you or your assistant ask it to. A server
started with `stride serve --transport http` can also keep a profile fresh on its own
and tell another program what changed, so that program no longer has to poll Stride.
Three pieces work together:

- **Background sync** imports recent activities, health, strength sets and the Coach
  week on a timetable.
- The **event journal** records each new fact, such as a new activity or the day's
  sleep, in the same database transaction as the data. Every import writes to it,
  whether you start it, your assistant starts it or the timetable does.
- The **webhook** sends each journal event to a receiver you run, signed with a secret
  that only you and the receiver know.

Each piece is off until you turn it on. Over stdio, with no server running, the
journal is still written and readable, but nothing runs in the background.

## Turn on background sync

Background sync needs two switches. Neither one is enough without the other:

1. In the server's config, `[scheduler] enabled = true` (see
   [config.example.toml](../config.example.toml)).
2. For each profile that should sync, a grant from the local CLI:

```sh
stride users allow-background-sync owner   # undo with: stride users deny-background-sync owner
```

Restart the server after changing the config. The grant takes effect on the next tick.
Both Garmin credentials should be in place (the Personal API key in the profile's
`garmin.env` and a Connect login), as for `stride sync`. A step whose credential is
missing is skipped.

### What a tick does

Each tick imports the profile's last two days of activities, then:

- **Health:** until the day's sleep is synced (you woke up), each tick reads the whole
  day. After that, it reads the daily summary (steps, calories, intensity minutes,
  stress and the other daily totals) and weigh-ins, which is two requests; these
  datasets show `refreshed_at`.
- **Yesterday, once a day:** the whole previous day is read once more after the watch's
  morning sync, so `stride health show --date <yesterday>` has the finished day's
  totals instead of the snapshot taken that morning. See
  [Keep daily totals fresh](#keep-daily-totals-fresh).
- **Strength sets:** read only after a new strength activity arrives.
- **Coach:** the current Monday–Sunday week is re-read every `coach_interval_minutes`,
  and also after Stride itself moved, placed or removed a session.

Ticks share Garmin with your assistant. A background tick starts only when no other
Garmin operation is running, and an assistant's request makes it stop at its next
step. A tick is journaled like `stride sync` with the trigger `scheduler`. It never
becomes a manual run for `stride sync --resume` to continue.

### When ticks run

Times are local to `[scheduler] timezone` (an IANA name, `Asia/Riyadh` by default) and
follow daylight saving.

| Situation | Next tick | `mode` |
| --- | --- | --- |
| Inside a morning window (05:30–10:30) before the day's sleep is synced | `interval_minutes` of the window (15), also if the window opens before the night ends | `window` |
| Daytime, or the window after waking | `day_interval_minutes` (60) | `day` |
| Between `night_from` and `night_to` (23:00–05:00) | `night_interval_minutes`; `0` sleeps until the night ends | `night` or `night_off` |
| After failed ticks | Doubles each time, up to the day interval | `backoff` |
| Garmin refused both credentials | Only local checks run | `paused_credentials` |

Each interval varies by ±`jitter_percent` (10%) and is never shorter than
`min_interval_minutes` (5). A tick never sleeps past the start of a morning window,
nor past one of the `extra_ticks` (local times such as `["21:30"]`, for an evening
review; at night and in backoff too).
With the defaults that is a tick every 15 minutes from 05:30 until you wake up, then
one an hour until 23:00. After waking, most ticks make five Garmin requests: two for
activities and three for the daily summary and weigh-ins.

The day's sleep counts as synced once Garmin's sleep window is final. A watch that
uploads while you are still asleep can leave a tentative window (Garmin's
`sleepWindowConfirmationType` such as `ENHANCED_TENTATIVE`; the stored sleep record says
`confirmation: tentative`). That keeps the morning window's ticks going and records no
`sleep_synced`. When the final window arrives, the next tick records it. A night that is
still tentative when the morning windows close counts as it is.

The next tick's time is stored in the profile database, and the server compares it
with the wall clock at least once a minute. A restarted, or restored, server keeps the
timetable and runs a tick it missed as soon as it is back. Every tick logs
`background tick started` (its due time, how late it is, and the extra tick it stands
for) and `background tick finished`: mode, next tick, `duration_ms`, how many activities,
strength sets, health days and Coach weeks it saved, and due events. A clean tick logs it
at `info`. A tick with an error code logs it at `warn` with `failure` (`auth`,
`rate_limited`, `unavailable`, `timeout`, `parse`, `storage` or `other`), Garmin's
`http_status`, `consecutive_failures` and `since_last_success_s` (known once this server
has seen a successful tick, or one is stored).

### Keep daily totals fresh

A watch uploads to Garmin when it syncs with the phone, so the steps of an evening
workout can reach Garmin only the next morning. Stride therefore reads each day twice
more after its morning import:

- **During the day,** every tick after waking reads today's daily summary and
  weigh-ins again: with the defaults, once an hour until the night starts. Activities
  and the summary are read in the same tick, so a new activity and the totals come from
  the same watch upload; no separate activity trigger is needed. For anything fresher,
  an assistant calls `sync_health_v1` for today on the user's request.
- **Once the day is over,** the next morning's first tick that sees the night's sleep
  (`sleep_synced`) reads the whole previous day again, over the same connection as
  today's import. The night's sleep proves the watch has uploaded since midnight. If no
  sleep has arrived when the morning windows close (10:30 by default), or at the first
  tick of the day if there are no windows, the previous day is read once anyway; a sleep
  that arrives later (a late wake-up) still brings the final read. So the previous day
  is read at most twice, and a failed read is retried on the next tick. With both
  credentials the read fetches the whole day, even one Stride never stored. Without a
  working Connect login, only that day's daily summary and weigh-ins are read again,
  and only if the day was stored.

The final read costs eight requests once a day (sixteen when the fallback ran first),
and the summary refresh three per tick. Older days are not read again: a range that went
stale is refreshed with `stride sync` or `stride health sync`. Heart rate, Body Battery,
SpO2 and HRV samples of today are not refreshed during the day; they come in full with
the final read.

When Garmin refuses a credential, Stride records one `garmin_session_expired` event
and stops using that credential. It tries again once you sign in again or save a new
key, which changes the credential's file.

### Check it

```sh
stride scheduler status   # mode, last and next tick, last error code
stride scheduler tick     # run one tick now, as the server would
```

An assistant sees the same state in `get_capabilities_v1` under `scheduler`
(`enabled`, `mode`, `last_tick_at`, `next_tick_at`, `last_error`). `last_error` is a
short code (`garmin_credential_refused`, `garmin_rate_limited` or
`garmin_unavailable`) and never contains paths, keys or Garmin responses.

## Events

`get_events_v1` (MCP) and `stride events list` read the journal in ascending `seq`
order. Pass `next_after_seq` (CLI `--after`) to continue; `more: false` means you are
caught up. Events are kept for 30 days. Background ticks prune older ones, and so does
`stride events prune`.

A payload carries only types, dates and Garmin IDs. It never includes names, weight,
heart rate, sleep values or anything else measured; read those with the matching
tool. One fact is one event: re-importing the same data records nothing new.

| `type` | When | `date` | `data` |
| --- | --- | --- | --- |
| `activity_created` | A newly stored activity that started at most 48 hours before the import | UTC start date | `garmin_id`, `sport` |
| `sleep_synced` | The day's sleep arrived with an end time, meaning you woke up | Garmin calendar date | `date` |
| `weight_recorded` | A weigh-in with a time not seen before that day | Garmin calendar date | `date`, `observed_at` |
| `daily_summary_updated` | Yesterday's stored daily totals changed when they were read again, usually by the morning's final read | Garmin calendar date | `date` |
| `coach_schedule_changed` | A Coach week re-import found a changed schedule, or Stride moved, placed or removed a session | Window start | `window_start`, `window_end`, `origin` (`garmin` or `stride`) |
| `workout_due_no_activity` | At the day's check time, a Coach session of the day has no activity of its sport | Session date | `schedule_id`, `date`, `workout_id` |
| `garmin_session_expired` | Garmin refused a credential (once per episode) | — | `kind` (`connect_session` or `personal_key`) |

Health days older than yesterday and first imports of long periods stay quiet, so a
backfill does not flood the journal. `daily_summary_updated` compares the daily totals
with the stored ones, so the first import of a day records nothing and a refresh that
only changes the watch's sync time does not count. "Yesterday" is the day before the
import in `[scheduler] timezone`; today's totals change all day and are never reported.

### Due workouts

`workout_due_no_activity` is checked once a day, at a local time per weekday set in
`[scheduler.due]`: Sunday to Thursday at 21:00 and Friday and Saturday at 13:00 by
default. Before the check, that tick refreshes activities and the Coach week. A session
is reported only if all of these hold:

- Garmin has not linked an activity to it.
- Stride did not move or remove it, and no such change is still unresolved.
- No stored activity of the same sport family (running, cycling, swimming, strength,
  walking, rowing, yoga or Pilates) started that local day.

A session whose sport is too broad to compare, such as `other`, counts as done once
the day has any activity. The check needs background sync to be on.

## Send events to a webhook

### Set it up

1. In the server's config, set `[webhook] enabled = true` and `url` to your receiver.
   The URL must use `https`. Plain `http` is accepted only for a literal loopback
   address such as `http://127.0.0.1:9000/...`.
2. Generate a secret of at least 16 characters and add it to each profile's private
   `garmin.env`, beside the profile database. That file already holds the Personal API
   key, so append a line rather than replacing the file, and keep the file mode `0600`:

   ```sh
   # Run as the account that owns the profile's data directory.
   printf 'STRIDE_WEBHOOK_SECRET="%s"\n' "$(openssl rand -hex 32)" >> /path/to/data/garmin.env
   ```

   Give the receiver the same value through its own secret store. If the receiver
   expects a [signature style](#signature-styles) other than Stride's own, set
   `signature_style` too; a Standard Webhooks receiver usually hands you a
   `whsec_…` secret, which goes into `garmin.env` unchanged. The secret is never
   part of `config.toml`. Stride does not print it, log it or return it in errors,
   `config show`, `doctor` or capabilities.
3. Check the path and the secret, then restart the server:

   ```sh
   stride webhook test --profile owner   # one signed `ping`; shows the HTTP status
   stride doctor                         # also checks the receiver's host, without the secret
   ```

A profile without a valid secret keeps its events in the journal and sends nothing.

### Requests

Each event is one `POST` with a JSON body of at most 1 KiB:

```json
{"schema":1,"event_id":"0a0b…","seq":412,"type":"activity_created",
 "occurred_at":"2026-12-02T16:50:11.000Z","profile":"owner","date":"2026-12-02",
 "data":{"garmin_id":"…","sport":"strength_training"}}
```

Every request carries these headers, whatever the signature style:

| Header | Value |
| --- | --- |
| `Content-Type` | `application/json` |
| `X-Stride-Event-Id` | Same as `event_id`; stays the same on every retry |
| `X-Stride-Event-Type` | Same as `type` |
| `X-Stride-Timestamp` | Unix seconds when this attempt was signed |

With the default `signature_style = "stride"`, the proof is one more header:

| Header | Value |
| --- | --- |
| `X-Stride-Signature` | `v1=` followed by the hex HMAC-SHA256 of `timestamp + "." + body` under the secret |

`profile` is the user name from the access registry. `stride webhook test` sends
`"type":"ping"`, which receivers may ignore.

### Signature styles

Some receivers only accept a signature format they already know. `[webhook]
signature_style` picks the proof Stride adds; the body, the headers above, retries and
the secret's location stay the same. In the table, `secret` is the UTF-8 bytes of
`STRIDE_WEBHOOK_SECRET`, `body` the raw request body, `id` the `event_id` and `t` the
attempt's Unix seconds (the same value as `X-Stride-Timestamp`).

| `signature_style` | Headers added | Signed string and encoding |
| --- | --- | --- |
| `stride` (default) | `X-Stride-Signature: v1=<hex>` | HMAC-SHA256 of `t.body`, lowercase hex |
| `standard-webhooks` | `webhook-id: <id>`, `webhook-timestamp: <t>`, `webhook-signature: v1,<base64>` | HMAC-SHA256 of `id.t.body`, standard Base64 with padding |
| `stripe` | `<signature_header>: t=<t>,v1=<hex>` (default `Stripe-Signature`) | HMAC-SHA256 of `t.body`, lowercase hex |
| `github` | `X-Hub-Signature-256: sha256=<hex>` | HMAC-SHA256 of `body` only, lowercase hex |
| `bearer` | `Authorization: Bearer <secret>` | None: the secret itself is sent |

- **Standard Webhooks key.** When the secret starts with `whsec_`, the rest is decoded
  from Base64 and the HMAC uses those raw bytes, as the [Standard
  Webhooks](https://www.standardwebhooks.com/) specification and its libraries do. Without
  the prefix, the UTF-8 bytes of the secret are used, which third-party Standard Webhooks
  libraries do not expect: keep the secret in the `whsec_<base64>` form for them. An
  invalid Base64 value after `whsec_` is a configuration error and nothing is sent.
- **Stripe key.** The secret is used as is, including any `whsec_` prefix, like
  Stripe's own libraries.
- **`github` and `bearer`** do not sign the time, so a receiver cannot reject replayed
  requests by age; prefer an HMAC style with a timestamp. `bearer` sends the secret
  itself on every request: use it only over `https`. Stride never logs it.
- `webhook-id` is the `event_id`, so a retried event keeps the same id. For
  `stride webhook test`, it is the ping's own id.

`stride webhook test` prints the style it used. A receiver that refuses the ping
(for example with 401) usually expects another style or another secret.

### Delivery

The server's sender checks every 10 seconds, sending up to 20 events per profile per
pass in `seq` order, on its own thread. It never waits for Garmin.

- **2xx:** the event is `delivered` and never sent again.
- **408, 429, 5xx, a timeout or a network error:** retried after 30 s, then 60 s, 120 s
  and so on up to one hour, ±20%. A longer `Retry-After` from the receiver wins, up to
  one hour.
- **Any other status (for example 400, 401 or 410), or the last of `max_attempts`
  (8):** the event is closed as `dead`.
- **Events older than `max_age_hours` (24):** closed as `expired` without being sent.

Delivery is at least once: a receiver that answers too late may see the same
`event_id` again. `stride events list --state dead` shows what failed, and
`stride events retry SEQ` queues one event again from its first attempt.
`stride webhook deliver` runs one pass by hand. Redirects are not followed.

The server logs each attempt with the event's `seq`, the receiver's `status`, `attempt`,
`duration_ms` and `event_age_s`: `webhook delivered` at `info`, and at `warn`
`webhook delivery will be retried` (with `failure` and `retry_in_s`) or
`webhook event closed as dead`. Bodies and signatures are never logged.

### Verify the signature

The receiver must check the signature before trusting the body. It should also reject
old timestamps and drop `event_id`s it has already handled. This sketch uses only the
Python standard library:

```python
import hashlib
import hmac
import json
import time

TOLERANCE_SECONDS = 300
seen_event_ids = set()  # use durable storage in a real receiver


def accept(secret: bytes, headers: dict, body: bytes) -> dict | None:
    """Return the event if it is authentic, fresh and new; None otherwise."""
    timestamp = headers.get("X-Stride-Timestamp", "")
    signature = headers.get("X-Stride-Signature", "")
    if not timestamp.isdigit() or abs(time.time() - int(timestamp)) > TOLERANCE_SECONDS:
        return None
    expected = "v1=" + hmac.new(
        secret, timestamp.encode() + b"." + body, hashlib.sha256
    ).hexdigest()
    if not hmac.compare_digest(expected, signature):
        return None
    event = json.loads(body)
    if event["event_id"] in seen_event_ids:
        return None  # a retry of an event already handled: answer 2xx, do nothing
    seen_event_ids.add(event["event_id"])
    return event
```

The same check for the `standard-webhooks` and `stripe` styles, replacing the
signature lines above:

```python
import base64

# standard-webhooks: headers webhook-id, webhook-timestamp, webhook-signature
def standard_webhooks_ok(secret: str, headers: dict, body: bytes) -> bool:
    key = base64.b64decode(secret.removeprefix("whsec_")) if secret.startswith("whsec_") else secret.encode()
    signed = f'{headers["webhook-id"]}.{headers["webhook-timestamp"]}.'.encode() + body
    expected = "v1," + base64.b64encode(hmac.new(key, signed, hashlib.sha256).digest()).decode()
    # The header may list several space-separated signatures during key rotation.
    return any(hmac.compare_digest(expected, s) for s in headers["webhook-signature"].split())

# stripe: one header such as Stripe-Signature: t=1764694211,v1=<hex>
def stripe_ok(secret: str, header: str, body: bytes) -> bool:
    parts = dict(item.split("=", 1) for item in header.split(","))
    expected = hmac.new(secret.encode(), parts["t"].encode() + b"." + body, hashlib.sha256).hexdigest()
    return hmac.compare_digest(expected, parts.get("v1", ""))
```

Check the timestamp's age and the `event_id` as in `accept` above. Sign the raw body
bytes exactly as received, before any JSON parsing. Answer 2xx
quickly and do slow work afterwards; any non-retryable answer closes the event as
`dead`.

### Stop polling

A receiver that used to ask Stride for changes every 15 minutes can drop that loop
once the webhook works. It can react to `sleep_synced`, `activity_created`,
`daily_summary_updated` or `workout_due_no_activity` and then read the details through
MCP. The explicit
`sync_*` tools stay available for imports on request.
