# Garmin Stride

**Your Garmin data, a terminal workspace, and an AI assistant that can help plan your training.**

[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)

[Get started](docs/getting-started.md) · [Usage guides](docs/README.md) ·
[CLI](docs/cli.md) · [Coach](docs/coach.md) · [Connect your assistant](docs/assistant.md)

Stride imports Garmin activities, health metrics, workouts and Coach schedules into
local SQLite. Browse them in the terminal or connect an AI assistant through MCP
to review your results and propose training changes. Drafts stay local until you
explicitly save them to Garmin.

One Rust binary. Embedded SQLite. No database server, Python sidecar or browser
runtime. Built for Linux ARM64 devices such as the Raspberry Pi Zero 2 W and
CardputerZero; Podman supports local development on macOS.

![Stride terminal Actions menu with History, Garmin, Training and Configuration sections](docs/assets/terminal-menu.png)

*The terminal menu of a freshly initialized profile, before any Garmin import.
Open it with `stride` or, in the development container, `mise run container:menu`.*

## What you can do

| Workflow | What Stride provides |
| --- | --- |
| Activity history | Import, search and browse completed sessions and recorded strength sets |
| Health and recovery | Sleep, heart rate, HRV, Body Battery, SpO₂, weight, daily summary and readiness |
| Standalone workouts | Browse reusable workouts; draft, review, save and request watch delivery |
| Garmin Coach | Read plans and weekly schedules; review explained changes to individual workouts; move, place or remove single sessions |
| Strength benchmarks | Inspect exact exercise evidence and review proposed 1RM updates |
| AI access | Local stdio or authenticated HTTP MCP, with separate permission for Garmin operations |

**Status:** early development. Activity and health imports, local drafts, Coach
workout adjustments and Garmin delivery are implemented. The HTTP server has been
run manually on a physical Raspberry Pi; CardputerZero and the installer remain
unvalidated on hardware. See [deployment notes](docs/deployment.md) for measured
results and limits. This is an independent project, not affiliated with Garmin.

## Quick start

Use macOS or Linux with the tools pinned in [mise.toml](mise.toml) and a platform
C/C++ linker toolchain already installed. No tools are installed by these commands.

```sh
git clone https://github.com/tysee/garmin-stride.git
cd garmin-stride
mise trust
mise run build
mise exec -- stride config init
mise exec -- stride init
mise exec -- stride setup
```

The guided setup prepares Garmin access and initial imports. From this checkout,
use `mise exec -- stride …` for the configured development binary, or export it once
for the examples below:

```sh
export PATH="$PWD/target/debug:$PATH"
export GARMIN_STRIDE_CONFIG="$PWD/config.toml"
stride                   # interactive terminal menu
stride ui --compact      # small-screen layout
```

Prefer not to build? [GitHub Releases](https://github.com/tysee/garmin-stride/releases)
carry an installer archive for Linux x86_64; package aarch64 yourself (see
[deployment](docs/deployment.md#raspberry-pi)). Have a release binary already? Put
it on PATH and pass `--config /absolute/path/config.toml`; neither Rust nor mise is
needed at runtime.
Follow [first-time setup](docs/getting-started.md) or the
[Podman workflow](docs/deployment.md#podman-development).

## CLI example: inspect your training week

After setup, replace the dates with your own week. The import reads Garmin and
updates local snapshots; the remaining commands below read those snapshots.

```sh
# Import the Coach week without changing the plan in Garmin.
stride coach sync --start 2026-10-26 --end 2026-11-01

# Inspect the plan, scheduled sessions and recent results.
stride coach show --start 2026-10-26 --end 2026-11-01
stride activities search --sport strength_training --limit 10
stride health show --date 2026-10-25

# Keep standalone workouts and proposed changes easy to find.
stride workout list --standalone
stride workout drafts

# Use structured output in scripts.
stride --json coach show --start 2026-10-26 --end 2026-11-01
```

Activity results and health must be [imported separately](docs/history-and-health.md).
Missing data stays explicit. See [CLI and terminal usage](docs/cli.md) for menu
navigation, pagination and commands against the running Podman profile.

## From results to reviewed changes

```text
Garmin → explicit import → local history and plan
                              ↓
                        AI proposes a draft
                              ↓
                        Review before → after
                              ↓
                     Explicit save → Garmin read-back
```

Example request for a [connected assistant](docs/assistant.md):

> Read my Push, Pull, Legs Coach plan and recent strength results. Propose changes
> for this week, explain the recommended weights and show before → after. Create
> local drafts only; do not save anything to Garmin.

Review the proposals in **Coach → Review drafts** or **Workout drafts**. Approve a
specific revision in a separate instruction to save it. Stride checks the source
revision, journals the write and verifies Garmin's response by reading it back.

Coach remains the calendar interface. Stride edits individual workout definitions and,
on your explicit instruction, moves one scheduled session to another date; it does
not shift the rest of a plan, change Coach preferences or replace Garmin's adaptive
algorithm. Nothing adjusts itself in the background: optional
[background sync](docs/background-and-webhooks.md) only imports. Read the complete
[Coach workflow](docs/coach.md) and [workout save/delivery flow](docs/workouts.md).

## Credentials and privacy

- A **Personal API key** reads activities and seven health datasets.
- A **Connect session** reads readiness, strength sets, workouts, Coach and devices,
  and supports explicit workout and benchmark writes through unofficial endpoints.
- A **Stride access key** authenticates HTTP MCP clients to one local profile.
- An optional **webhook secret** signs the event notifications Stride sends to a
  receiver you run; it lives only in the profile's private `garmin.env`.

Health imports need both Garmin credentials. Local MCP reads and local drafts are
available by default; agent access to Garmin requires an administrator grant.
Your assistant's client and model provider receive the data it reads. See
[configuration and privacy](docs/configuration.md) and
[MCP permissions](docs/assistant.md#garmin-writes-from-your-assistant).

## Documentation

Start with the [usage guide index](docs/README.md): setup, CLI, history and health,
Coach, workouts, benchmarks, MCP access, background sync and webhooks, deployment and
upgrades.

## Contributing

Bug reports, documentation fixes and focused pull requests are welcome. Read the
[contributing guide](CONTRIBUTING.md) for the development environment, checks and
pull request expectations, and follow the [Code of Conduct](CODE_OF_CONDUCT.md).
Report suspected vulnerabilities privately as described in the
[security policy](SECURITY.md).

## License

[MIT](LICENSE) © 2026 Garmin Stride contributors. Dependencies and the bundled Caddy
keep their own licenses. Garmin trademarks belong to their owners.
